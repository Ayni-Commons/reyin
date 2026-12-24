//! The native answer: proof that a person pressed a button in a window the page cannot reach.
//!
//! The webview's page script can fire any click handler of the interface, so a handler is not
//! proof of a person. The two things that need a person (the start of a batch
//! from a local file, and the five confirmed control calls) therefore ask a [`ConfirmPort`],
//! which shows a native operating-system dialog and answers with a [`NativeAnswer`] only when
//! the person pressed the confirming button. [`NativeAnswer`] has a private field and no public
//! constructor: only this file can make one (the real port below, or the test port under
//! `cfg(test)`), and [`crate::host::origin`] is the only code that accepts one.
//!
//! What the dialog shows is a [`ConfirmSummary`]: a kind, counts and names, never free text
//! taken from a payload.
//!
//! **The answer is bound to an operation, not only to a kind** (closing the residual of
//! BA-23). A dialog is opened for an [`Operation`]: the kind, the target (a flow or run), the
//! revision and a digest of what the dialog showed (the daemon's own `summary_hash` for an approval;
//! the run's change counter, step and label count for a run). The [`NativeAnswer`] remembers it, and
//! [`crate::host::origin`] spends it only on a call that names the same four things, so an answer
//! for one run, flow or summary cannot confirm another of the same kind. An answer is consumed by
//! the call it confirms, and only one that came after the dialog had been up for [`MIN_DIALOG_TIME`]
//! counts.
//!
//! **One dialog at a time.** [`GatedPort`] wraps every port: it refuses a second dialog while one is
//! open and for [`DIALOG_COOLDOWN`] after one closes, so a script that fires handlers cannot stack
//! dialogs or wear a person down with a stream of them.
//!
//! ```compile_fail,E0451
//! // An answer cannot be made outside this file: its fields are private.
//! use reyin_editor_ui::host::confirm::{ConfirmKind, NativeAnswer};
//! let _ = NativeAnswer { kind: ConfirmKind::StartBatch };
//! ```
//!
//! ```compile_fail,E0624
//! // An operation cannot be made outside this crate's host: the constructors are crate-private.
//! use reyin_editor_ui::host::confirm::{ConfirmKind, Operation};
//! let _ = Operation::target_only(ConfirmKind::ConfirmRun, "run-1");
//! ```
//!
//! ```compile_fail,E0382
//! // An answer is spent once: it is moved into the call that uses it.
//! fn spend(answer: reyin_editor_ui::host::confirm::NativeAnswer) {
//!     let operation = answer.operation().clone();
//!     drop(answer);
//!     let _ = answer.operation();
//!     let _ = operation;
//! }
//! ```

use reyin_editor_core::screens::{DisplayText, display_text};
use std::time::Duration;

/// What is being confirmed. Each kind has its own fixed sentence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfirmKind {
    /// Start printing a batch from a file the person chose.
    StartBatch,
    /// `flow.approve_import`: let an imported flow be turned on.
    ApproveImport,
    /// `flow.confirm_run`: print a run that is over a cap.
    ConfirmRun,
    /// `flow.resolve_run`: decide an interrupted run.
    ResolveRun,
    /// `automation.resume`: start automation again after a pause.
    ResumeAutomation,
    /// `connection.release`: let a quarantined connection deliver again.
    ReleaseConnection,
    /// Step 5: the person's choice after an interrupted batch. A label can print twice, so the
    /// editor asks in a window the page cannot click. Not a control call (no daemon confirmation).
    ResolveBatch,
    /// Step 5: start a batch a flow made and left waiting. Not confirmed by the daemon, so the
    /// editor itself asks in a window the page cannot click (BA-23).
    ReleaseBatch,
    /// Print a label pack now, from a file the person chose. Spent only on a pack start.
    StartPack,
    /// Add a label pack to the print queue. Starts nothing; spent only on a queue add.
    QueuePack,
    /// Continue a pack run that was paused (after a restart or by the person). Asked by
    /// the host itself: the daemon has nothing to confirm.
    ResumePack,
    /// Print the queue of batches and packs, for every printer or one. Asked by the
    /// host itself: the daemon has nothing to confirm. Spent only on a Print all.
    PrintQueue,
    /// Let one printer of the queue go on after a failure, a roll change or a pause. It
    /// sends labels, so it asks like Print all. Spent only on a Continue of a printer.
    ContinueQueueGroup,
    /// Print a pack with a key over a printer link that is not encrypted: asked once more,
    /// for this run only, never remembered. It shows the kind of link and never a key.
    SecretTransport,
    /// Save a pack file the person chose and reviewed. Asked by the host itself: bound to
    /// the SHA-256 of the canonical bytes the review showed. Spent only on an import.
    ImportPack,
    /// Delete one of the person's packs and its saved printer choices. Asked by the host
    /// itself. Spent only on a delete.
    DeletePack,
    /// Put back the previous version of one of the person's packs. Asked by the host
    /// itself: bound to the SHA-256 of the stored pack. Spent only on a restore.
    RestorePack,
}

impl ConfirmKind {
    /// The dialog title.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::StartBatch => "Print this batch?",
            Self::ApproveImport => "Allow this flow to run?",
            Self::ConfirmRun => "Print this run?",
            Self::ResolveRun => "Decide this run?",
            Self::ResumeAutomation => "Start automation again?",
            Self::ReleaseConnection => "Let this connection deliver again?",
            Self::ResolveBatch => "Continue this batch?",
            Self::ReleaseBatch => "Start this batch?",
            Self::StartPack => "Print these labels now?",
            Self::QueuePack => "Add these labels to the queue?",
            Self::ResumePack => "Continue printing this pack?",
            Self::PrintQueue => "Print the queue?",
            Self::ContinueQueueGroup => "Continue printing on this printer?",
            Self::SecretTransport => "Send the key over this connection?",
            Self::ImportPack => "Save this pack?",
            Self::DeletePack => "Delete this pack?",
            Self::RestorePack => "Put back the previous version of this pack?",
        }
    }
}

/// The operation a dialog is about: what a [`NativeAnswer`] confirms and what a call must name to
/// spend it. The fields are private and the constructors crate-private (used only by the control
/// adapters of `host/control/`, test `operation_is_made_only_by_the_control_adapters`), so the
/// interface cannot make one; it is built from what the host itself read from the daemon.
///
/// * `target`: the flow id or run id the call acts on (empty for a call that acts on nothing).
/// * `revision`: the flow revision of an approval, or the change counter (`seq`) of a run when the
///   dialog's facts were read.
/// * `digest`: what the dialog showed, as one text: the daemon's `summary_hash` for an approval; for
///   a run, the hold, the step and the label count; for a decision of an interrupted run, the action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operation {
    kind: ConfirmKind,
    target: String,
    revision: u64,
    digest: String,
}

impl Operation {
    /// An operation with all four parts.
    pub(crate) fn new(
        kind: ConfirmKind,
        target: impl Into<String>,
        revision: u64,
        digest: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            target: target.into(),
            revision,
            digest: digest.into(),
        }
    }

    /// An operation bound to a kind and a target only (a call with no revision or digest: resuming
    /// automation, releasing a connection, starting a batch).
    pub(crate) fn target_only(kind: ConfirmKind, target: impl Into<String>) -> Self {
        Self::new(kind, target, 0, "")
    }

    /// What kind of thing is confirmed.
    #[must_use]
    pub const fn kind(&self) -> ConfirmKind {
        self.kind
    }

    /// The flow, run or connection it acts on.
    #[must_use]
    pub fn target(&self) -> &str {
        &self.target
    }

    /// The flow revision or run change counter.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.revision
    }

    /// What the dialog showed, as one text (a hash, or the facts of a run).
    #[must_use]
    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// Whether `other` is the same operation: the same kind, target, revision and digest. Each part
    /// is compared on its own so a missing comparison is a one-line change a test must catch
    /// (checked by mutant runs).
    #[must_use]
    pub fn is_same_as(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.target == other.target
            && self.revision == other.revision
            && self.digest == other.digest
    }
}

/// What the dialog says: counts and names only. **Build it from host-side data** (the daemon's own
/// summary and hash, the engine's plan), never from interface state: a script can change what the
/// page shows by forging input events, but it cannot change what the host read from the daemon.
/// The import wizard builds its summaries this way.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmSummary {
    /// What is being confirmed: the dialog is about exactly this operation.
    pub operation: Operation,
    /// The name of the flow, connection or template (untrusted text, cleaned).
    pub name: Option<DisplayText>,
    /// How many labels this prints, when it prints.
    pub labels: Option<u64>,
    /// How many printers it uses, when it prints.
    pub printers: Option<u32>,
    /// How many places the flow sends to (an approval).
    pub destinations: Option<u32>,
    /// How many label designs the flow uses (an approval).
    pub templates: Option<u32>,
    /// How many copies the flow's print steps ask for in all (an approval).
    pub copies: Option<u64>,
    /// How many notification steps the flow has (an approval).
    pub notifications: Option<u32>,
    /// What else the dialog says.
    pub note: SummaryNote,
    /// The connections of this computer the flow is bound to, `(the flow's name, this computer's)`.
    /// An approval states them, because the person's page chose them.
    pub connections: Vec<(DisplayText, DisplayText)>,
    /// Which of [`ConfirmSummary::connections`] had a name cut in the middle to fit (same order; a
    /// missing entry is `false`). The dialog marks such a line "(shortened)".
    pub connections_cut: Vec<bool>,
    /// A count that reaches this number is shown as "N or more" (the summary keeps at most that many
    /// lines of a list, so the true number may be higher).
    pub at_least: Option<u32>,
    /// The printer of each role of a pack, `(role, printer)`, as the host holds them now.
    pub printer_lines: Vec<(DisplayText, DisplayText)>,
    /// How many labels with a problem the person chose to leave out.
    pub dropped: Option<u64>,
    /// The send also remembers these printers for the pack.
    pub remembers: bool,
    /// How many queue items the dialog covers.
    pub items: Option<u32>,
    /// The label size the person must have loaded before Continue.
    pub roll: Option<DisplayText>,
    /// The titles of the queue items the dialog covers, in queue order. The dialog
    /// lists the first [`MAX_ITEM_LINES`] and counts the rest.
    pub item_titles: Vec<DisplayText>,
    /// Each printer's share of the labels, `(printer, labels)`.
    pub printer_shares: Vec<(DisplayText, u64)>,
    /// The facts of a pack the dialog is about.
    pub pack: Option<PackFacts>,
}

/// What a pack dialog says about the pack, built from the pack the host holds (never from the page).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackFacts {
    /// How many labels (members) the pack has.
    pub members: u32,
    /// The titles of the labels, in order; the dialog lists the first [`MAX_ITEM_LINES`].
    pub titles: Vec<DisplayText>,
    /// Label designs the pack names that are in the library.
    pub templates_found: u32,
    /// Label designs it names that are not.
    pub templates_missing: u32,
    /// The printer roles it uses.
    pub roles: Vec<DisplayText>,
    /// How many keys it asks for at print time.
    pub key_prompts: u32,
    /// How many key fields of a label design it fills from a column of the data.
    pub secret_columns: u32,
    /// How many of its label designs are key labels (an id starting `key:`).
    pub key_templates: u32,
    /// The SHA-256 of the canonical bytes (an import), as hex.
    pub sha256: Option<String>,
    /// A pack with this id is saved already: both are kept.
    pub keeps_both: bool,
}

/// The most printer lines a dialog lists by name; the rest are counted.
pub const MAX_PRINTER_LINES: usize = 8;

/// The most item titles a queue dialog lists by name; the rest are counted.
pub const MAX_ITEM_LINES: usize = 8;

/// `text` cleaned and, when it is longer than `max` characters, cut **in the middle** (head, an
/// ellipsis, tail), so two names that share their first characters still read differently. The flag
/// says whether it was cut.
#[must_use]
pub fn middle_cut(text: &str, max: usize) -> (DisplayText, bool) {
    let whole = display_text(text, 10_000);
    let chars: Vec<char> = whole.as_str().chars().collect();
    if chars.len() <= max || max < 3 {
        return (display_text(whole.as_str(), max), chars.len() > max);
    }
    let tail = (max - 1) / 2;
    let head = max - 1 - tail;
    let mut cut: String = chars[..head].iter().collect();
    cut.push('\u{2026}');
    cut.extend(&chars[chars.len() - tail..]);
    (display_text(&cut, max), true)
}

/// The most bound connections a dialog lists by name; the rest are counted.
pub const MAX_CONNECTION_LINES: usize = 8;

/// What a dialog says besides its counts. Fixed sentences only: no daemon text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SummaryNote {
    /// No label count is part of this dialog.
    None,
    /// The count is the count of the one step that hit the limit: a later step is checked again
    /// and may ask again.
    UpToThisStep,
    /// The service gave no count for this run.
    NotShown,
    /// The labels of an interrupted pack run that may have printed are sent again.
    DoubtfulAgain,
    /// The labels of a paused pack run that may have printed are not sent again.
    DoubtfulLeft,
    /// The labels left in a part of a pack run that waited more than 24 hours are not sent.
    ExpiredLeft,
    /// The step of an interrupted run is tried again.
    RetryStep,
    /// The step of an interrupted run is skipped: not done again.
    SkipStep,
    /// A pack that asks for a key: the key is typed now and never saved.
    KeyAtPrintTime,
    /// The printer's link is not encrypted; the key would travel in the clear.
    LinkNotEncrypted,
    /// An imported pack is saved and nothing else happens.
    NothingPrintedNothingBound,
    /// A deleted pack is gone.
    CannotBeUndone,
    /// A restored pack swaps places with its previous version, so nothing is lost.
    KeepsCurrentAsPrevious,
}

impl SummaryNote {
    /// The sentence of the dialog.
    #[must_use]
    pub const fn sentence(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::UpToThisStep => {
                Some("Up to this many labels for this step. A later step may ask again.")
            }
            Self::NotShown => Some("The number of labels is not shown by the service."),
            Self::KeyAtPrintTime => {
                Some(reyin_editor_core::screens::pack::key::ASKED_AT_PRINT_TIME)
            }
            Self::LinkNotEncrypted => Some(
                "The connection to the printer is not encrypted. Anyone on the network could read the key while it is sent. Confirm only if you trust this network. This is asked again for every run.",
            ),
            Self::NothingPrintedNothingBound => {
                Some("Nothing is printed, and no printer or label design is bound.")
            }
            Self::CannotBeUndone => Some("This cannot be undone."),
            Self::KeepsCurrentAsPrevious => {
                Some("The pack you have now becomes its previous version, so you can switch back.")
            }
            Self::DoubtfulAgain => Some(
                "Labels were going out when the run stopped. They are sent again, so some may come out twice.",
            ),
            Self::DoubtfulLeft => Some(
                "A label may or may not have printed. It is not sent again: check which labels came out.",
            ),
            Self::ExpiredLeft => Some(
                "The labels left in the part that waited more than 24 hours are not sent, so fewer labels than this may come out.",
            ),
            Self::RetryStep => Some(
                "The step that was interrupted is tried again. It may be done twice if nobody knows whether it finished.",
            ),
            Self::SkipStep => Some(
                "The step that was interrupted is skipped: it is not done again, and the run goes on after it. Labels it already printed stay printed, and a batch it already started is left as it is (cancel it under Batches if you do not want it).",
            ),
        }
    }
}

impl ConfirmSummary {
    /// A summary of `operation` with nothing else in it yet.
    #[must_use]
    pub fn new(operation: Operation) -> Self {
        Self {
            operation,
            name: None,
            labels: None,
            printers: None,
            destinations: None,
            templates: None,
            copies: None,
            notifications: None,
            note: SummaryNote::None,
            connections: Vec::new(),
            connections_cut: Vec::new(),
            at_least: None,
            printer_lines: Vec::new(),
            dropped: None,
            remembers: false,
            items: None,
            roll: None,
            item_titles: Vec::new(),
            printer_shares: Vec::new(),
            pack: None,
        }
    }

    /// What kind of thing the dialog is about.
    #[must_use]
    pub const fn kind(&self) -> ConfirmKind {
        self.operation.kind()
    }

    /// The dialog body: fixed words and the numbers and name above.
    #[must_use]
    pub fn body(&self) -> String {
        let mut lines = Vec::new();
        if let Some(name) = &self.name {
            lines.push(format!("Name: {name}"));
        }
        if let Some(items) = self.items {
            lines.push(format!("Items: {items}"));
        }
        if let Some(labels) = self.labels {
            lines.push(format!("Labels: {labels}"));
        }
        if let Some(roll) = &self.roll {
            lines.push(format!("The roll to load: {roll}"));
        }
        if let Some(sentence) = self.note.sentence() {
            lines.push(sentence.to_owned());
        }
        let counted = |count: u64| match self.at_least {
            Some(cap) if count >= u64::from(cap) => format!("{cap} or more"),
            _ => count.to_string(),
        };
        for (word, count) in [
            ("Printers", self.printers.map(u64::from)),
            ("Places it sends to", self.destinations.map(u64::from)),
            ("Label designs", self.templates.map(u64::from)),
            ("Notifications", self.notifications.map(u64::from)),
        ] {
            if let Some(count) = count {
                lines.push(format!("{word}: {}", counted(count)));
            }
        }
        if let Some(copies) = self.copies {
            lines.push(format!("Copies in all: {copies}"));
        }
        for (at, (alias, host)) in self
            .connections
            .iter()
            .enumerate()
            .take(MAX_CONNECTION_LINES)
        {
            let cut = self.connections_cut.get(at).copied().unwrap_or(false);
            let mark = if cut { " (shortened)" } else { "" };
            lines.push(format!("Connection: {alias} = {host}{mark}"));
        }
        if self.connections.len() > MAX_CONNECTION_LINES {
            lines.push(format!(
                "and {} more connections",
                self.connections.len() - MAX_CONNECTION_LINES
            ));
        }
        for (role, printer) in self.printer_lines.iter().take(MAX_PRINTER_LINES) {
            lines.push(format!("Printer: {role} = {printer}"));
        }
        if self.printer_lines.len() > MAX_PRINTER_LINES {
            lines.push(format!(
                "and {} more printers",
                self.printer_lines.len() - MAX_PRINTER_LINES
            ));
        }
        for title in self.item_titles.iter().take(MAX_ITEM_LINES) {
            lines.push(format!("Item: {title}"));
        }
        if self.item_titles.len() > MAX_ITEM_LINES {
            lines.push(format!(
                "and {} more items",
                self.item_titles.len() - MAX_ITEM_LINES
            ));
        }
        for (printer, labels) in self.printer_shares.iter().take(MAX_PRINTER_LINES) {
            lines.push(format!("Printer share: {printer} = {labels} labels"));
        }
        if self.printer_shares.len() > MAX_PRINTER_LINES {
            lines.push(format!(
                "and {} more printers",
                self.printer_shares.len() - MAX_PRINTER_LINES
            ));
        }
        if let Some(pack) = &self.pack {
            lines.extend(pack.lines());
        }
        if let Some(dropped) = self.dropped.filter(|d| *d > 0) {
            lines.push(format!(
                "Labels with a problem that are left out: {dropped}"
            ));
        }
        if self.remembers {
            lines.push("These printers are remembered for this pack.".to_owned());
        }
        lines.push("Only press Confirm if you started this yourself.".to_owned());
        lines.join("\n")
    }
}

impl PackFacts {
    /// The dialog lines: counts, the first titles, the designs, the roles, the keys, the digest.
    fn lines(&self) -> Vec<String> {
        let mut lines = vec![format!("Labels in the pack: {}", self.members)];
        for title in self.titles.iter().take(MAX_ITEM_LINES) {
            lines.push(format!("Label: {title}"));
        }
        if self.titles.len() > MAX_ITEM_LINES {
            lines.push(format!(
                "and {} more labels",
                self.titles.len() - MAX_ITEM_LINES
            ));
        }
        lines.push(format!(
            "Label designs found: {}, not found: {}",
            self.templates_found, self.templates_missing
        ));
        for role in self.roles.iter().take(MAX_PRINTER_LINES) {
            lines.push(format!("Printer role: {role}"));
        }
        if self.key_prompts > 0 {
            lines.push(format!("Keys asked at print time: {}", self.key_prompts));
        }
        if self.secret_columns > 0 {
            lines.push(format!(
                "Key fields filled from a column of the data: {}",
                self.secret_columns
            ));
        }
        if self.key_templates > 0 {
            lines.push(format!("Key label designs: {}", self.key_templates));
        }
        if let Some(hash) = &self.sha256 {
            let groups: Vec<String> = hash
                .as_bytes()
                .chunks(8)
                .map(|c| String::from_utf8_lossy(c).into_owned())
                .collect();
            lines.push(format!("SHA-256: {}", groups.join(" ")));
        }
        if self.keeps_both {
            lines.push("A pack like this is saved already. Both are kept.".to_owned());
        }
        lines
    }
}

/// The shortest time a dialog must have been on screen before a confirming answer counts. The
/// native message boxes make the confirming button the default one and `rfd` cannot change that,
/// so a key press that lands on the box (for example a Return typed into a field a moment before
/// the page fired a click handler) would confirm at once; no person reads and decides in less.
pub const MIN_DIALOG_TIME: Duration = Duration::from_millis(700);

/// The answer of a person who confirmed one operation. It cannot be made outside this file, copied
/// or kept, and it remembers what the dialog was about: [`crate::host::origin`] consumes it only for
/// that operation (kind, target, revision and digest), so an answer for one dialog cannot be spent
/// on another run, flow or summary.
#[derive(Debug)]
#[must_use = "an answer that is not used confirms nothing"]
pub struct NativeAnswer {
    operation: Operation,
}

impl NativeAnswer {
    /// What the dialog that was answered was about.
    #[must_use]
    pub fn operation(&self) -> &Operation {
        &self.operation
    }
}

/// The one place an answer is made from the outcome of a dialog: only a confirmation that came
/// after the dialog had been up for [`MIN_DIALOG_TIME`] counts.
#[cfg(any(test, feature = "desktop"))]
fn answer(operation: Operation, confirmed: bool, shown_for: Duration) -> Option<NativeAnswer> {
    (confirmed && shown_for >= MIN_DIALOG_TIME).then_some(NativeAnswer { operation })
}

/// Something that asks a person in a window the page cannot reach.
pub trait ConfirmPort {
    /// Show `summary` and wait. `Some` only when the person confirmed.
    fn ask(&self, summary: ConfirmSummary) -> Option<NativeAnswer>;

    /// Whether the last `ask` answered `None` because the gate did not open a window (one was open
    /// or had just closed) and not because the person cancelled. Callers turn it into
    /// `ApiError::dialog_busy()` instead of "declined".
    fn refused_by_gate(&self) -> bool {
        false
    }

    /// The identity of the gate this port goes through, `None` for a port that is not gated. The
    /// host's real port must have one (test `the_hosts_port_and_pickers_go_through_one_gate`).
    fn gate_id(&self) -> Option<usize> {
        None
    }
}

/// How long after a dialog closes the next one may open. Counted from the close, whether the person
/// confirmed or not.
pub const DIALOG_COOLDOWN: Duration = Duration::from_secs(3);

/// A clock the gate reads, so a test needs no waiting. The time is since an arbitrary start.
pub trait Clock {
    /// The time now.
    fn now(&self) -> Duration;
}

/// The real clock: a monotonic one.
#[derive(Debug)]
pub struct MonotonicClock(std::time::Instant);

impl Default for MonotonicClock {
    fn default() -> Self {
        Self(std::time::Instant::now())
    }
}

impl Clock for MonotonicClock {
    fn now(&self) -> Duration {
        self.0.elapsed()
    }
}

/// The rule of the dialogs: one open at a time, and [`DIALOG_COOLDOWN`] after one closes. One
/// [`Gate`] is shared by every native window of the host (the confirmation dialogs and the file
/// dialogs), so a script that fires handlers cannot stack windows or wear a person down with a
/// stream of them. A window that is refused answers as if it had been cancelled.
pub struct Gate {
    clock: std::rc::Rc<dyn Clock>,
    open: std::cell::Cell<bool>,
    closed_at: std::cell::Cell<Option<Duration>>,
    /// The last `enter` was refused (not a window the person cancelled).
    refused: std::cell::Cell<bool>,
}

/// A window the gate let open. Dropping it (the window closed, or the code that showed it
/// panicked) closes it in the gate and starts the cool-down.
pub struct GateGuard(std::rc::Rc<Gate>);

impl Drop for GateGuard {
    fn drop(&mut self) {
        self.0.open.set(false);
        self.0.closed_at.set(Some(self.0.clock.now()));
    }
}

impl Gate {
    /// A gate reading `clock`.
    #[must_use]
    pub fn new(clock: std::rc::Rc<dyn Clock>) -> std::rc::Rc<Self> {
        std::rc::Rc::new(Self {
            clock,
            open: std::cell::Cell::new(false),
            closed_at: std::cell::Cell::new(None),
            refused: std::cell::Cell::new(false),
        })
    }

    /// Let a window open, or `None` while one is open or inside the cool-down.
    pub fn enter(self: &std::rc::Rc<Self>) -> Option<GateGuard> {
        if self.open.get() {
            self.refused.set(true);
            return None;
        }
        if let Some(closed) = self.closed_at.get()
            && self.clock.now() < closed + DIALOG_COOLDOWN
        {
            self.refused.set(true);
            return None;
        }
        self.refused.set(false);
        self.open.set(true);
        Some(GateGuard(std::rc::Rc::clone(self)))
    }

    /// An identity for tests and scans: two ports or pickers on one gate have the same one.
    #[must_use]
    pub fn id(self: &std::rc::Rc<Self>) -> usize {
        std::rc::Rc::as_ptr(self) as usize
    }
}

thread_local! {
    static SHARED: std::rc::Rc<Gate> = Gate::new(std::rc::Rc::new(MonotonicClock::default()));
}

/// The gate of this (UI) thread: the one every real window of the host goes through.
#[must_use]
pub fn shared_gate() -> std::rc::Rc<Gate> {
    SHARED.with(std::rc::Rc::clone)
}

/// A port that goes through a [`Gate`]. Every port the host gives an adapter is wrapped in one
/// ([`gated`]); a dialog refused here answers `None`, like a cancelled one, and nothing is sent.
pub struct GatedPort {
    inner: std::rc::Rc<dyn ConfirmPort>,
    gate: std::rc::Rc<Gate>,
}

impl GatedPort {
    /// Wrap `inner` on a gate of its own, reading `clock` (tests).
    #[must_use]
    pub fn new(inner: std::rc::Rc<dyn ConfirmPort>, clock: std::rc::Rc<dyn Clock>) -> Self {
        Self::on(inner, Gate::new(clock))
    }

    /// Wrap `inner` on `gate`.
    #[must_use]
    pub fn on(inner: std::rc::Rc<dyn ConfirmPort>, gate: std::rc::Rc<Gate>) -> Self {
        Self { inner, gate }
    }
}

impl ConfirmPort for GatedPort {
    fn ask(&self, summary: ConfirmSummary) -> Option<NativeAnswer> {
        // The guard closes the window in the gate whatever happens inside `ask`.
        let _open = self.gate.enter()?;
        self.inner.ask(summary)
    }

    fn refused_by_gate(&self) -> bool {
        self.gate.refused.get()
    }

    fn gate_id(&self) -> Option<usize> {
        Some(self.gate.id())
    }
}

/// `port` behind a [`GatedPort`] on the thread's shared gate: the one gate of every real window.
#[must_use]
pub fn gated(port: std::rc::Rc<dyn ConfirmPort>) -> std::rc::Rc<dyn ConfirmPort> {
    std::rc::Rc::new(GatedPort::on(port, shared_gate()))
}

/// A port for builds without the native dialog (no `desktop` feature): it never asks anyone and
/// never answers, so a call that needs a person is declined and nothing is sent.
#[derive(Debug, Default)]
pub struct NoDialogPort;

impl ConfirmPort for NoDialogPort {
    fn ask(&self, _summary: ConfirmSummary) -> Option<NativeAnswer> {
        None
    }
}

/// The operating system's own message box (desktop builds). Kept dumb on purpose: it formats
/// the summary, times the dialog and maps the button. It cannot be built on a host without the
/// webview libraries, so it is a lab item to check by hand (see the pull request).
#[cfg(feature = "desktop")]
#[derive(Debug, Default)]
pub struct NativeDialogPort;

#[cfg(feature = "desktop")]
impl ConfirmPort for NativeDialogPort {
    fn ask(&self, summary: ConfirmSummary) -> Option<NativeAnswer> {
        let shown = std::time::Instant::now();
        let result = rfd::MessageDialog::new()
            .set_level(rfd::MessageLevel::Warning)
            .set_title(summary.kind().title())
            .set_description(summary.body())
            .set_buttons(rfd::MessageButtons::OkCancelCustom(
                "Confirm".to_owned(),
                "Cancel".to_owned(),
            ))
            .show();
        // Without rfd's `common-controls-v6` feature, Windows draws a plain message box whose
        // buttons are "OK" and "Cancel", so the custom text is lost and the answer is `Ok`.
        let confirmed = match result {
            rfd::MessageDialogResult::Ok => true,
            rfd::MessageDialogResult::Custom(label) => label == "Confirm",
            _ => false,
        };
        answer(summary.operation, confirmed, shown.elapsed())
    }
}

/// A port for tests: answers as scripted, after the scripted time, and counts how often it
/// was asked.
#[cfg(test)]
pub struct TestPort {
    /// Whether the person "confirms".
    pub confirm: bool,
    /// How long the dialog "was up" (an injected clock).
    pub shown_for: Duration,
    /// How many times it was asked.
    pub asked: std::cell::Cell<u32>,
    /// What each dialog showed, in order.
    pub seen: std::cell::RefCell<Vec<ConfirmSummary>>,
}

#[cfg(test)]
impl TestPort {
    /// A person who reads the dialog and confirms (or not).
    pub fn person(confirm: bool) -> Self {
        Self {
            confirm,
            shown_for: Duration::from_secs(3),
            asked: std::cell::Cell::new(0),
            seen: std::cell::RefCell::new(Vec::new()),
        }
    }

    /// What each dialog showed, in order.
    pub fn summaries(&self) -> Vec<ConfirmSummary> {
        self.seen.borrow().clone()
    }
}

#[cfg(test)]
impl ConfirmPort for TestPort {
    fn ask(&self, summary: ConfirmSummary) -> Option<NativeAnswer> {
        self.asked.set(self.asked.get() + 1);
        self.seen.borrow_mut().push(summary.clone());
        answer(summary.operation, self.confirm, self.shown_for)
    }
}

/// A port that runs a hook the moment it is asked (a test can look at what the daemon has seen
/// by then), then answers as a person who confirms (or not).
#[cfg(test)]
pub struct SpyPort {
    inner: TestPort,
    on_ask: Box<dyn Fn()>,
}

#[cfg(test)]
impl SpyPort {
    /// A person who confirms (or not), after `on_ask` ran.
    pub fn new(confirm: bool, on_ask: impl Fn() + 'static) -> Self {
        Self {
            inner: TestPort::person(confirm),
            on_ask: Box::new(on_ask),
        }
    }

    /// How many times the dialog was asked.
    pub fn asked(&self) -> u32 {
        self.inner.asked.get()
    }
}

#[cfg(test)]
impl ConfirmPort for SpyPort {
    fn ask(&self, summary: ConfirmSummary) -> Option<NativeAnswer> {
        (self.on_ask)();
        self.inner.ask(summary)
    }
}

/// A port that hands every summary it is asked to a hook (a test reads what the window would say),
/// then confirms.
#[cfg(test)]
pub struct SummarySpy {
    on_summary: Box<dyn Fn(&ConfirmSummary)>,
}

#[cfg(test)]
impl SummarySpy {
    /// A person who confirms after `on_summary` saw the summary.
    pub fn new(on_summary: impl Fn(&ConfirmSummary) + 'static) -> Self {
        Self {
            on_summary: Box::new(on_summary),
        }
    }
}

#[cfg(test)]
impl ConfirmPort for SummarySpy {
    fn ask(&self, summary: ConfirmSummary) -> Option<NativeAnswer> {
        (self.on_summary)(&summary);
        answer(summary.operation, true, Duration::from_secs(3))
    }
}

/// A port that confirms, but for the wrong kind of dialog: whatever it is asked, it answers as if
/// the person had confirmed `answers_for` (the same target, revision and digest). It proves an
/// answer cannot be spent on another call.
#[cfg(test)]
pub struct MislabelledPort {
    /// The kind every answer is given for.
    pub answers_for: ConfirmKind,
}

#[cfg(test)]
impl ConfirmPort for MislabelledPort {
    fn ask(&self, summary: ConfirmSummary) -> Option<NativeAnswer> {
        let operation = Operation {
            kind: self.answers_for,
            ..summary.operation
        };
        answer(operation, true, Duration::from_secs(3))
    }
}

/// A port that confirms, but for another operation of the same kind: whatever it is asked, it
/// answers as if the person had confirmed the operation it was built with. It proves an answer for
/// one run, flow or summary cannot be spent on another (the residual of BA-23).
#[cfg(test)]
pub struct OtherOperationPort {
    /// The operation every answer is given for.
    pub answers_for: Operation,
    /// How many times it was asked.
    pub asked: std::cell::Cell<u32>,
}

#[cfg(test)]
impl OtherOperationPort {
    /// A person who confirms `operation` whatever the dialog shows.
    pub fn answering(operation: Operation) -> Self {
        Self {
            answers_for: operation,
            asked: std::cell::Cell::new(0),
        }
    }
}

#[cfg(test)]
impl ConfirmPort for OtherOperationPort {
    fn ask(&self, _summary: ConfirmSummary) -> Option<NativeAnswer> {
        self.asked.set(self.asked.get() + 1);
        answer(self.answers_for.clone(), true, Duration::from_secs(3))
    }
}

/// A person who confirms every window except one kind, and who is shown what each window said.
/// It records the kind, the note and the whole body of every window, so a test can prove that no
/// window ever held a key.
#[cfg(test)]
pub struct KindPort {
    /// The kind of window the person declines (`None`: confirms all).
    pub decline: Option<ConfirmKind>,
    /// What each window was: kind, fixed note, full text.
    pub seen: std::cell::RefCell<Vec<(ConfirmKind, SummaryNote, String)>>,
}

#[cfg(test)]
impl KindPort {
    /// A person who declines windows of `decline` and confirms the others.
    pub fn declining(decline: Option<ConfirmKind>) -> Self {
        Self {
            decline,
            seen: std::cell::RefCell::new(Vec::new()),
        }
    }

    /// The kinds asked, in order.
    pub fn kinds(&self) -> Vec<ConfirmKind> {
        self.seen.borrow().iter().map(|(k, _, _)| *k).collect()
    }
}

#[cfg(test)]
impl ConfirmPort for KindPort {
    fn ask(&self, summary: ConfirmSummary) -> Option<NativeAnswer> {
        let kind = summary.kind();
        self.seen
            .borrow_mut()
            .push((kind, summary.note, summary.body()));
        let confirm = self.decline != Some(kind);
        answer(summary.operation, confirm, Duration::from_secs(3))
    }
}

/// A clock a test moves by hand.
#[cfg(test)]
#[derive(Default)]
pub struct ManualClock(pub std::cell::Cell<Duration>);

#[cfg(test)]
impl ManualClock {
    /// Move the clock on by `by`.
    pub fn advance(&self, by: Duration) {
        self.0.set(self.0.get() + by);
    }
}

#[cfg(test)]
impl Clock for ManualClock {
    fn now(&self) -> Duration {
        self.0.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    fn summary(kind: ConfirmKind) -> ConfirmSummary {
        ConfirmSummary::new(Operation::target_only(kind, "x"))
    }

    #[test]
    fn an_answer_remembers_the_operation_it_was_given_for() {
        let port = TestPort::person(true);
        let operation = Operation::new(ConfirmKind::ConfirmRun, "run-1", 7, "cap|s1|12");
        let answer = port
            .ask(ConfirmSummary::new(operation.clone()))
            .expect("confirmed");
        assert_eq!(answer.operation(), &operation);
        assert_eq!(answer.operation().kind(), ConfirmKind::ConfirmRun);
    }

    #[test]
    fn two_long_names_that_share_their_start_read_differently_and_are_marked() {
        // A cut at the end made these two read the same.
        let one = format!("{}-alpha", "x".repeat(60));
        let two = format!("{}-bravo", "x".repeat(60));
        let (a, a_cut) = middle_cut(&one, 40);
        let (b, b_cut) = middle_cut(&two, 40);
        assert!(a_cut && b_cut);
        assert_ne!(a, b, "{a:?} {b:?}");
        assert!(a.as_str().chars().count() <= 40 && a.as_str().contains('\u{2026}'));
        assert!(a.as_str().ends_with("alpha") && b.as_str().ends_with("bravo"));
        // A short name is not touched and not marked.
        let (short, cut) = middle_cut("harbor-label", 40);
        assert_eq!((short.as_str(), cut), ("harbor-label", false));
        // The dialog marks the line of a shortened name, and only that line.
        let mut summary = summary(ConfirmKind::ApproveImport);
        summary.connections = vec![
            (a, display_text("host-1", 40)),
            (display_text("b", 40), display_text("h", 40)),
        ];
        summary.connections_cut = vec![true, false];
        let body = summary.body();
        let marked: Vec<&str> = body.lines().filter(|l| l.contains("(shortened)")).collect();
        assert_eq!(marked.len(), 1, "{body}");
        assert!(marked[0].starts_with("Connection: x"), "{body}");
    }

    #[test]
    fn the_dialog_body_keeps_its_lines_for_every_corpus_string() {
        // Every text the native window shows comes from `display_text`, so no corpus string adds a
        // line, a control character or a direction character to the body.
        use reyin_editor_core::screens::corpus::XSS_CORPUS;
        let build = |text: &str| {
            let mut summary = summary(ConfirmKind::ApproveImport);
            summary.name = Some(display_text(text, 80));
            summary.labels = Some(3);
            summary.items = Some(2);
            summary.roll = Some(display_text(text, 40));
            summary.item_titles = vec![display_text(text, 80), display_text(text, 80)];
            summary.printer_shares = vec![(display_text(text, 80), 4)];
            summary.connections = vec![(display_text(text, 40), display_text(text, 40))];
            let (shortened, cut) = middle_cut(text, 8);
            summary
                .connections
                .push((shortened, display_text(text, 40)));
            summary.connections_cut = vec![false, cut];
            summary.body()
        };
        let want = build("plain").lines().count();
        for text in XSS_CORPUS {
            let body = build(text);
            assert_eq!(body.lines().count(), want, "{text:?}: {body:?}");
            for c in body.chars() {
                assert!(
                    c == '\n'
                        || !(c.is_control()
                            || matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')),
                    "{text:?}: {c:?} in {body:?}"
                );
            }
        }
    }

    #[test]
    fn an_answer_faster_than_a_person_can_read_is_refused() {
        for (millis, counts) in [
            (0, false),
            (50, false),
            (699, false),
            (700, true),
            (5_000, true),
        ] {
            let port = TestPort {
                confirm: true,
                shown_for: Duration::from_millis(millis),
                asked: std::cell::Cell::new(0),
                seen: std::cell::RefCell::new(Vec::new()),
            };
            assert_eq!(
                port.ask(summary(ConfirmKind::StartBatch)).is_some(),
                counts,
                "{millis} ms"
            );
        }
        // A cancel is never an answer, however long the dialog was up.
        let cancel = TestPort::person(false);
        assert!(cancel.ask(summary(ConfirmKind::StartBatch)).is_none());
    }

    #[test]
    fn operations_differ_in_any_one_part() {
        let base = Operation::new(ConfirmKind::ApproveImport, "flow-a", 3, "hash-1");
        assert!(base.is_same_as(&base.clone()));
        for other in [
            Operation::new(ConfirmKind::ConfirmRun, "flow-a", 3, "hash-1"),
            Operation::new(ConfirmKind::ApproveImport, "flow-b", 3, "hash-1"),
            Operation::new(ConfirmKind::ApproveImport, "flow-a", 4, "hash-1"),
            Operation::new(ConfirmKind::ApproveImport, "flow-a", 3, "hash-2"),
        ] {
            assert!(!base.is_same_as(&other), "{other:?}");
        }
    }

    /// A port that counts its dialogs and takes `shown` of the (manual) clock to answer.
    struct Slow {
        clock: Rc<ManualClock>,
        shown: Duration,
        asked: std::cell::Cell<u32>,
    }

    impl ConfirmPort for Slow {
        fn ask(&self, summary: ConfirmSummary) -> Option<NativeAnswer> {
            self.asked.set(self.asked.get() + 1);
            self.clock.advance(self.shown);
            answer(summary.operation, true, self.shown)
        }
    }

    #[test]
    fn one_dialog_at_a_time_and_a_cooldown() {
        let clock = Rc::new(ManualClock::default());
        let inner = Rc::new(Slow {
            clock: clock.clone(),
            shown: Duration::from_secs(2),
            asked: std::cell::Cell::new(0),
        });
        let gate = GatedPort::new(inner.clone(), clock.clone());
        // The first dialog opens.
        assert!(gate.ask(summary(ConfirmKind::ConfirmRun)).is_some());
        assert_eq!(inner.asked.get(), 1);
        // Right after it closed, none opens (a confirmed dialog counts too).
        assert!(gate.ask(summary(ConfirmKind::ApproveImport)).is_none());
        clock.advance(DIALOG_COOLDOWN - Duration::from_millis(1));
        assert!(gate.ask(summary(ConfirmKind::ApproveImport)).is_none());
        assert_eq!(inner.asked.get(), 1, "a refused dialog is never shown");
        // After the cool-down the next one opens.
        clock.advance(Duration::from_millis(1));
        assert!(gate.ask(summary(ConfirmKind::ApproveImport)).is_some());
        assert_eq!(inner.asked.get(), 2);
    }

    #[test]
    fn a_dialog_cannot_open_inside_a_dialog() {
        struct Reentrant {
            gate: std::cell::RefCell<Option<Rc<GatedPort>>>,
            inner_answer: std::cell::Cell<Option<bool>>,
        }
        impl ConfirmPort for Reentrant {
            fn ask(&self, summary: ConfirmSummary) -> Option<NativeAnswer> {
                // While this dialog is open, another one is asked for (a handler fired meanwhile).
                let gate = self.gate.borrow().clone().expect("gate");
                self.inner_answer
                    .set(Some(gate.ask(summary.clone()).is_some()));
                answer(summary.operation, true, Duration::from_secs(1))
            }
        }
        let clock = Rc::new(ManualClock::default());
        let port = Rc::new(Reentrant {
            gate: std::cell::RefCell::new(None),
            inner_answer: std::cell::Cell::new(None),
        });
        let gate = Rc::new(GatedPort::new(port.clone(), clock));
        *port.gate.borrow_mut() = Some(gate.clone());
        assert!(gate.ask(summary(ConfirmKind::ConfirmRun)).is_some());
        assert_eq!(port.inner_answer.get(), Some(false), "no second dialog");
    }

    #[test]
    fn a_cancelled_dialog_starts_the_cooldown_too() {
        // One gate, one port that cancels: the second ask never reaches it until the wait is over.
        let clock = Rc::new(ManualClock::default());
        let inner = Rc::new(TestPort::person(false));
        let gate = GatedPort::new(inner.clone(), clock.clone());
        assert!(gate.ask(summary(ConfirmKind::ConfirmRun)).is_none());
        assert_eq!(inner.asked.get(), 1, "the cancelled dialog was shown");
        assert!(gate.ask(summary(ConfirmKind::ConfirmRun)).is_none());
        assert_eq!(inner.asked.get(), 1, "the next one waits: it was not shown");
        clock.advance(DIALOG_COOLDOWN);
        assert!(gate.ask(summary(ConfirmKind::ConfirmRun)).is_none());
        assert_eq!(inner.asked.get(), 2, "after the wait it is shown again");
    }

    #[test]
    fn a_panic_inside_a_dialog_does_not_lock_the_gate() {
        struct Panics;
        impl ConfirmPort for Panics {
            fn ask(&self, _summary: ConfirmSummary) -> Option<NativeAnswer> {
                panic!("the window failed");
            }
        }
        let clock = Rc::new(ManualClock::default());
        let gate = Gate::new(clock.clone());
        let broken = GatedPort::on(Rc::new(Panics), Rc::clone(&gate));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            broken.ask(summary(ConfirmKind::ConfirmRun))
        }));
        assert!(result.is_err());
        // The gate was released (and the wait started): after it, a window opens again.
        let inner = Rc::new(TestPort::person(true));
        let fine = GatedPort::on(inner.clone(), gate);
        assert!(fine.ask(summary(ConfirmKind::ConfirmRun)).is_none());
        clock.advance(DIALOG_COOLDOWN);
        assert!(fine.ask(summary(ConfirmKind::ConfirmRun)).is_some());
        assert_eq!(inner.asked.get(), 1);
    }

    #[test]
    fn ports_on_one_gate_share_the_wait_and_the_shared_gate_is_one_per_thread() {
        let clock = Rc::new(ManualClock::default());
        let gate = Gate::new(clock);
        let (a, b) = (
            Rc::new(TestPort::person(true)),
            Rc::new(TestPort::person(true)),
        );
        let (first, second) = (
            GatedPort::on(a.clone(), Rc::clone(&gate)),
            GatedPort::on(b.clone(), Rc::clone(&gate)),
        );
        assert!(first.ask(summary(ConfirmKind::ConfirmRun)).is_some());
        assert!(
            second.ask(summary(ConfirmKind::ApproveImport)).is_none(),
            "a second port on the same gate waits too"
        );
        assert_eq!((a.asked.get(), b.asked.get()), (1, 0));
        assert_eq!(first.gate_id(), second.gate_id());
        assert!(TestPort::person(true).gate_id().is_none());
        assert_eq!(shared_gate().id(), shared_gate().id());
        assert_eq!(
            gated(Rc::new(TestPort::person(true))).gate_id(),
            Some(shared_gate().id())
        );
    }

    #[test]
    fn the_dialog_says_the_label_count_is_for_one_step_or_not_shown() {
        let mut shown = summary(ConfirmKind::ConfirmRun);
        shown.labels = Some(240);
        shown.note = SummaryNote::UpToThisStep;
        let body = shown.body();
        assert!(body.contains("Labels: 240"), "{body}");
        assert!(body.contains("A later step may ask again"), "{body}");
        let mut unknown = summary(ConfirmKind::ConfirmRun);
        unknown.note = SummaryNote::NotShown;
        assert!(unknown.body().contains("not shown by the service"));
        assert!(!unknown.body().contains("Labels:"));
    }
}
