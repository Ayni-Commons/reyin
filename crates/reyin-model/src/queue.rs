//! The print queue contract (decision D2): one contract, exactly one owner per build
//! target. On native and desktop builds `reyin_batch::queue::QueueService` owns the queue;
//! on web (wasm) the editor's `WebQueue` owns it. Both implement [`PrintQueueContract`] and
//! pass the same conformance tests. Native-only operations (labels, packs, batches, secrets)
//! are in the extension trait [`NativeQueueOps`].
//! The behaviours are numbered Q1 to Q19 in the tests.
//!
//! This module has no I/O and no runtime; it compiles for `wasm32-unknown-unknown`.

use std::fmt;
use std::pin::Pin;

use bytes::Bytes;
use futures_core::Stream;
use serde::{Deserialize, Serialize};

use crate::capabilities::IntRange;
use crate::ids::PrinterId;
use crate::media::MediaSize;
use crate::options::PrintOptions;
use crate::units::{Dpi, Um};

/// The identifier of a queue item, opaque text chosen by the owner.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct QueueItemId(pub String);

impl QueueItemId {
    /// The text form.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for QueueItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What kind of item a queue entry is.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum QueueItemKind {
    /// A rendered picture (the web queue's only kind).
    Picture,
    /// One label document (a held core job).
    Label,
    /// A label pack run.
    Pack,
    /// A batch run.
    Batch,
}

/// The state of an item, or of its share on one printer.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum QueueItemState {
    /// Waiting for its turn (or for a confirmed release, Q1).
    Pending,
    /// Waits for a person to type a secret.
    AwaitingSecret,
    /// Printing.
    Running,
    /// Stopped by a printer problem, a restart or a person.
    Paused,
    /// Done.
    Completed,
    /// Ended with failures.
    Failed,
    /// Canceled.
    Canceled,
    /// Cannot resume after a restart (a secret was not kept): removable only.
    NotResumable,
}

impl QueueItemState {
    /// Whether the item has ended (completed, failed or canceled).
    pub fn ended(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Canceled)
    }
}

/// Why a printer group is paused.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "reason")]
#[non_exhaustive]
pub enum GroupPause {
    /// A person paused the queue.
    User,
    /// An item failed on this printer (Q4).
    Error,
    /// The next item needs another label size: load the roll and confirm (Q5).
    RollChange {
        /// The item that waits.
        item: QueueItemId,
        /// The label size to load.
        size: MediaSize,
    },
    /// The next item waits for a secret a person has to type.
    NeedsSecret {
        /// The item that waits.
        item: QueueItemId,
    },
}

/// The state of one printer group.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "state")]
#[non_exhaustive]
pub enum GroupState {
    /// Nothing released for this printer; nothing waits for a person either.
    Idle,
    /// Items for this printer are released in turn.
    Running,
    /// Nothing is released for this printer until a person acts.
    Paused {
        /// Why.
        pause: GroupPause,
    },
}

/// One item's share on one printer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct QueueShare {
    /// The printer.
    pub printer: PrinterId,
    /// Prints for this printer in all.
    pub prints: u64,
    /// Prints already sent to this printer (Q7).
    pub sent: u64,
    /// The state of the item on this printer.
    pub state: QueueItemState,
}

impl QueueShare {
    /// A share of `prints` on `printer`, none sent yet.
    pub fn new(printer: PrinterId, prints: u64, state: QueueItemState) -> Self {
        Self {
            printer,
            prints,
            sent: 0,
            state,
        }
    }

    /// With `sent` prints already sent to the printer.
    pub fn with_sent(mut self, sent: u64) -> Self {
        self.sent = sent;
        self
    }
}

/// One queue item. Ids, counts and a title only: never a field value or a secret.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct QueueItem {
    /// The item.
    pub id: QueueItemId,
    /// Its kind.
    pub kind: QueueItemKind,
    /// The title (never derived from a value).
    pub title: String,
    /// Copies asked for (pictures and labels; 1 for runs).
    pub copies: u32,
    /// Per-printer shares, in printer order.
    pub shares: Vec<QueueShare>,
    /// The overall state.
    pub state: QueueItemState,
    /// Why it failed, when it did: a short reason with no field value (Q12).
    pub failure: Option<String>,
    /// A secret is involved: the item lives in this process only.
    pub secret: bool,
}

impl QueueItem {
    /// An item with one copy, no shares, no failure and no secret.
    pub fn new(
        id: QueueItemId,
        kind: QueueItemKind,
        title: impl Into<String>,
        state: QueueItemState,
    ) -> Self {
        Self {
            id,
            kind,
            title: title.into(),
            copies: 1,
            shares: Vec::new(),
            state,
            failure: None,
            secret: false,
        }
    }

    /// With `copies` copies.
    pub fn with_copies(mut self, copies: u32) -> Self {
        self.copies = copies;
        self
    }

    /// With per-printer shares.
    pub fn with_shares(mut self, shares: Vec<QueueShare>) -> Self {
        self.shares = shares;
        self
    }

    /// With a failure reason (short, no field value; Q12).
    pub fn with_failure(mut self, reason: impl Into<String>) -> Self {
        self.failure = Some(reason.into());
        self
    }

    /// Marked as involving a secret.
    pub fn with_secret(mut self, secret: bool) -> Self {
        self.secret = secret;
        self
    }
}

/// The items of one printer, in release order (Q3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct QueueGroup {
    /// The printer.
    pub printer: PrinterId,
    /// The group state.
    pub state: GroupState,
    /// Its items, in order.
    pub items: Vec<QueueItemId>,
}

impl QueueGroup {
    /// A group for `printer` in `state` with `items` in release order.
    pub fn new(printer: PrinterId, state: GroupState, items: Vec<QueueItemId>) -> Self {
        Self {
            printer,
            state,
            items,
        }
    }
}

/// What [`PrintQueueContract::print_all`] covers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "scope", content = "printer")]
#[non_exhaustive]
pub enum PrintScope {
    /// Every printer.
    All,
    /// One printer.
    Printer(PrinterId),
}

/// The queue revision a person was shown. It rises on every change visible in `list` or
/// `groups` except the progress of shares already released (`sent`, and `Pending` to
/// `Running` to `Completed`); a release with a stale revision releases nothing (Q1, Q15).
#[derive(
    Copy, Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct QueueRevision(pub u64);

/// Proof that a person confirmed what they were shown: the revision of that view.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct ConfirmationToken {
    /// The revision the person confirmed.
    pub revision: QueueRevision,
}

impl ConfirmationToken {
    /// A token for `revision`.
    pub fn new(revision: QueueRevision) -> Self {
        Self { revision }
    }
}

/// What a confirmed release or continue did.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum ReleaseOutcome {
    /// The queue was what the person was shown: the items in scope were released, once.
    Released,
    /// The queue changed after the person was shown it: nothing was released.
    Changed,
}

/// What [`PrintQueueContract::set_copies`] did.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct CopiesChange {
    /// Counter values the old copies used are not returned: the counter shows a gap.
    pub counter_gap: bool,
    /// When the item's counter values are assigned, if its template has a counter.
    pub counter_note: Option<CounterNote>,
}

impl CopiesChange {
    /// A change with no counter gap and no counter note.
    pub fn new() -> Self {
        Self {
            counter_gap: false,
            counter_note: None,
        }
    }

    /// With a counter gap.
    pub fn with_counter_gap(mut self, gap: bool) -> Self {
        self.counter_gap = gap;
        self
    }

    /// With a counter note.
    pub fn with_counter_note(mut self, note: CounterNote) -> Self {
        self.counter_note = Some(note);
        self
    }
}

impl Default for CopiesChange {
    fn default() -> Self {
        Self::new()
    }
}

/// When counter values of an item are assigned.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum CounterNote {
    /// A label: counter values were assigned when it was added.
    AssignedWhenAdded,
    /// A batch or pack: counter values are assigned when a chunk is printed.
    AssignedWhenPrinting,
}

/// Totals over the whole queue.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct QueueTotals {
    /// The current revision, to put in a [`ConfirmationToken`].
    pub revision: QueueRevision,
    /// Items in the queue.
    pub items: usize,
    /// Prints not yet sent.
    pub pending_prints: u64,
    /// Prints sent.
    pub sent_prints: u64,
    /// Items that ended with failures.
    pub failed: usize,
}

impl QueueTotals {
    /// Totals at `revision`.
    pub fn new(
        revision: QueueRevision,
        items: usize,
        pending_prints: u64,
        sent_prints: u64,
        failed: usize,
    ) -> Self {
        Self {
            revision,
            items,
            pending_prints,
            sent_prints,
            failed,
        }
    }
}

/// Queue events: ids and counts only.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "event")]
#[non_exhaustive]
pub enum QueueEvent {
    /// The list changed.
    QueueChanged {
        /// Items now.
        items: usize,
        /// The new revision.
        revision: QueueRevision,
    },
    /// A printer group changed state.
    GroupStateChanged {
        /// The printer.
        printer: PrinterId,
    },
    /// One copy of an item was sent.
    CopySent {
        /// The item.
        item: QueueItemId,
        /// The printer.
        printer: PrinterId,
        /// Copies sent so far on that printer.
        sent: u64,
    },
    /// Events were lost (a lagging subscriber): read `list`, `groups` and `totals` again.
    Resync,
}

/// Which queue limit was exceeded (Q8).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum QueueLimit {
    /// Too many items (`queue-items`).
    Items,
    /// Too many pending prints (`queue-prints`).
    Prints,
    /// Too many pending bytes (`queue-spool`).
    Spool,
    /// Copies out of range for one item.
    Copies,
    /// One picture too large.
    PictureBytes,
}

/// Queue errors. Every owner maps its own errors onto these.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", tag = "error")]
#[non_exhaustive]
pub enum QueueError {
    /// No such item.
    #[error("no such queue item `{item}`")]
    UnknownItem {
        /// The item.
        item: QueueItemId,
    },
    /// A limit was exceeded; nothing was changed.
    #[error("queue limit exceeded: {limit:?}")]
    TooLarge {
        /// Which limit.
        limit: QueueLimit,
    },
    /// Copies below those already sent (Q7).
    #[error("copies {asked} below the {sent} already sent")]
    CopiesBelowSent {
        /// Asked for.
        asked: u32,
        /// Already sent.
        sent: u64,
    },
    /// The operation is refused in the item's current state (started, ended, wrong kind).
    #[error("not allowed in this state: {reason}")]
    InvalidState {
        /// A short reason (no value).
        reason: String,
    },
    /// The owner does not support this (see [`QueueCapabilities`], Q11).
    #[error("not supported by this queue: {feature}")]
    Unsupported {
        /// The capability name.
        feature: String,
    },
    /// A storage or engine error of the owner.
    #[error("queue backend error: {message}")]
    Backend {
        /// A short message (no value, no path).
        message: String,
    },
}

/// Raw print adjustments a person chose, in micrometres. Stored with an item as chosen and
/// resolved against the printer's ranges only at release, by the owner (Q10).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct PrintAdjust {
    /// Extra feed after the label (becomes the tear-off offset).
    pub extra_feed_um: i32,
    /// Move the image right on the label (becomes the media left offset).
    pub shift_right_um: i32,
    /// Move the image down on the label (becomes the media top offset).
    pub shift_down_um: i32,
}

/// The adjustments to send, as [`PrintOptions`] fields.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct ResolvedAdjust {
    /// For [`PrintOptions::tear_offset`].
    pub tear_offset: Option<Um>,
    /// For [`PrintOptions::media_left_offset`].
    pub media_left_offset: Option<Um>,
    /// For [`PrintOptions::media_top_offset`].
    pub media_top_offset: Option<Um>,
}

impl ResolvedAdjust {
    /// Write the three fields into `options` (each `None` clears the field).
    pub fn apply_to(self, options: &mut PrintOptions) {
        options.tear_offset = self.tear_offset;
        options.media_left_offset = self.media_left_offset;
        options.media_top_offset = self.media_top_offset;
    }
}

impl PrintAdjust {
    /// Adjustments from the three values.
    pub fn new(extra_feed_um: i32, shift_right_um: i32, shift_down_um: i32) -> Self {
        Self {
            extra_feed_um,
            shift_right_um,
            shift_down_um,
        }
    }

    /// Resolve against the printer's ranges (`Capabilities::tear_offset` and
    /// `Capabilities::media_offset`). A printer without a range refuses the whole job when
    /// the field is sent, so:
    ///
    /// - extra feed becomes `tear_offset` only with a tear range, clamped to it, and only
    ///   when the clamped value is above zero;
    /// - each shift becomes `media_left_offset` / `media_top_offset` only with a
    ///   media-offset range, a zero shift is left out, any other is clamped to it.
    ///
    /// A range with `max < min` clamps to `min`.
    pub fn resolve(
        self,
        tear_range: Option<IntRange>,
        offset_range: Option<IntRange>,
    ) -> ResolvedAdjust {
        let clamp = |v: i32, r: IntRange| v.clamp(r.min, r.max.max(r.min));
        let tear_offset = tear_range
            .map(|r| clamp(self.extra_feed_um, r))
            .filter(|um| *um > 0)
            .map(Um);
        let (media_left_offset, media_top_offset) = match offset_range {
            None => (None, None),
            Some(r) => {
                let one = |v: i32| (v != 0).then(|| Um(clamp(v, r)));
                (one(self.shift_right_um), one(self.shift_down_um))
            }
        };
        ResolvedAdjust {
            tear_offset,
            media_left_offset,
            media_top_offset,
        }
    }
}

/// A rendered picture to queue (the editor's "Add to queue"). Its serde form is for
/// transfer and tests only: it is not a storage format, and owners keep their own.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct PictureJob {
    /// The PNG bytes, as rendered.
    pub png: Bytes,
    /// The label size (`length: None` for continuous stock).
    pub media_size: MediaSize,
    /// The resolution the picture was rendered at.
    pub dpi: Dpi,
    /// Copies, at least 1.
    pub copies: u32,
    /// The title shown in the queue (never a field value).
    pub title: String,
    /// The printer.
    pub printer: PrinterId,
    /// Raw adjustments, resolved only at release (Q10).
    pub adjust: PrintAdjust,
    /// The picture shows a secret value: the owner keeps the item in memory only (never
    /// stored, gone after a restart). Defaults to `true` (the safe choice) when absent from
    /// serialized input and in [`PictureJob::new`]; clear it with
    /// [`with_contains_secrets`](Self::with_contains_secrets) only when the picture is known
    /// to hold no secret.
    #[serde(default = "default_true")]
    pub contains_secrets: bool,
}

fn default_true() -> bool {
    true
}

impl PictureJob {
    /// A picture job with no adjustments, treated as containing secrets (memory-only).
    pub fn new(
        png: Bytes,
        media_size: MediaSize,
        dpi: Dpi,
        copies: u32,
        title: impl Into<String>,
        printer: PrinterId,
    ) -> Self {
        Self {
            png,
            media_size,
            dpi,
            copies,
            title: title.into(),
            printer,
            adjust: PrintAdjust::default(),
            contains_secrets: true,
        }
    }

    /// Whether the picture shows a secret value.
    pub fn with_contains_secrets(mut self, contains_secrets: bool) -> Self {
        self.contains_secrets = contains_secrets;
        self
    }

    /// With adjustments.
    pub fn with_adjust(mut self, adjust: PrintAdjust) -> Self {
        self.adjust = adjust;
        self
    }
}

/// What an owner supports. The UI shows every feature that is `false` as missing (Q11).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[non_exhaustive]
pub struct QueueCapabilities {
    /// Picture items ([`PrintQueueContract::add_picture`]).
    pub pictures: bool,
    /// Label document items ([`NativeQueueOps::add_label`]).
    pub labels: bool,
    /// Label pack items.
    pub packs: bool,
    /// Batch items.
    pub batches: bool,
    /// Items survive a crash or restart (they come back idle, Q2).
    pub crash_recovery: bool,
    /// Items with secret values.
    pub secret_items: bool,
    /// Template counters.
    pub counters: bool,
    /// Pausing one printer group without the others.
    pub per_printer_pause: bool,
    /// Pausing for a roll change (Q5).
    pub roll_change: bool,
    /// Native confirmation windows for release.
    pub confirm_native: bool,
}

impl QueueCapabilities {
    /// Everything supported.
    pub fn all() -> Self {
        Self {
            pictures: true,
            labels: true,
            packs: true,
            batches: true,
            crash_recovery: true,
            secret_items: true,
            counters: true,
            per_printer_pause: true,
            roll_change: true,
            confirm_native: true,
        }
    }

    /// Nothing supported; enable features with the `with_*` methods.
    pub fn none() -> Self {
        Self::default()
    }

    /// With picture items.
    pub fn with_pictures(mut self, on: bool) -> Self {
        self.pictures = on;
        self
    }

    /// With label items.
    pub fn with_labels(mut self, on: bool) -> Self {
        self.labels = on;
        self
    }

    /// With pack items.
    pub fn with_packs(mut self, on: bool) -> Self {
        self.packs = on;
        self
    }

    /// With batch items.
    pub fn with_batches(mut self, on: bool) -> Self {
        self.batches = on;
        self
    }

    /// With crash recovery.
    pub fn with_crash_recovery(mut self, on: bool) -> Self {
        self.crash_recovery = on;
        self
    }

    /// With secret items.
    pub fn with_secret_items(mut self, on: bool) -> Self {
        self.secret_items = on;
        self
    }

    /// With counters.
    pub fn with_counters(mut self, on: bool) -> Self {
        self.counters = on;
        self
    }

    /// With per-printer pause.
    pub fn with_per_printer_pause(mut self, on: bool) -> Self {
        self.per_printer_pause = on;
        self
    }

    /// With roll-change pauses.
    pub fn with_roll_change(mut self, on: bool) -> Self {
        self.roll_change = on;
        self
    }

    /// With native confirmation windows.
    pub fn with_confirm_native(mut self, on: bool) -> Self {
        self.confirm_native = on;
        self
    }

    /// The names of the features not supported, for the UI.
    pub fn missing(&self) -> Vec<&'static str> {
        [
            ("pictures", self.pictures),
            ("labels", self.labels),
            ("packs", self.packs),
            ("batches", self.batches),
            ("crash_recovery", self.crash_recovery),
            ("secret_items", self.secret_items),
            ("counters", self.counters),
            ("per_printer_pause", self.per_printer_pause),
            ("roll_change", self.roll_change),
            ("confirm_native", self.confirm_native),
        ]
        .into_iter()
        .filter_map(|(name, on)| (!on).then_some(name))
        .collect()
    }
}

/// A stream of queue events. Not `Send`, so that a single-threaded web owner can implement it.
pub type QueueEvents = Pin<Box<dyn Stream<Item = QueueEvent>>>;

/// The print queue contract. Exactly one owner per build target implements it (D2).
#[async_trait::async_trait(?Send)]
pub trait PrintQueueContract {
    /// What this owner supports.
    fn capabilities(&self) -> QueueCapabilities;

    /// Queue a rendered picture. Nothing is sent until a confirmed
    /// [`print_all`](Self::print_all) (Q1).
    ///
    /// # Errors
    /// [`QueueError::TooLarge`] when a limit would be exceeded (Q8);
    /// [`QueueError::Unsupported`] without `pictures`.
    async fn add_picture(&self, job: PictureJob) -> Result<QueueItemId, QueueError>;

    /// The items in queue order.
    ///
    /// # Errors
    /// [`QueueError::Backend`].
    async fn list(&self) -> Result<Vec<QueueItem>, QueueError>;

    /// The items grouped by printer, each group in release order (Q3).
    ///
    /// # Errors
    /// [`QueueError::Backend`].
    async fn groups(&self) -> Result<Vec<QueueGroup>, QueueError>;

    /// Totals and the current revision.
    ///
    /// # Errors
    /// [`QueueError::Backend`].
    async fn totals(&self) -> Result<QueueTotals, QueueError>;

    /// Move `item` before `before` (`None`: to the end of its printer group). Only items not
    /// started on any printer move (Q3).
    ///
    /// # Errors
    /// [`QueueError::UnknownItem`]; [`QueueError::InvalidState`] for a started item or a
    /// `before` in another printer group.
    async fn move_item(
        &self,
        item: &QueueItemId,
        before: Option<&QueueItemId>,
    ) -> Result<(), QueueError>;

    /// Change the copies of a picture or label item.
    ///
    /// # Errors
    /// [`QueueError::CopiesBelowSent`] (Q7), [`QueueError::TooLarge`],
    /// [`QueueError::InvalidState`] for runs.
    async fn set_copies(&self, item: &QueueItemId, copies: u32)
    -> Result<CopiesChange, QueueError>;

    /// Remove an item (cancels it if it has not ended).
    ///
    /// # Errors
    /// [`QueueError::UnknownItem`].
    async fn remove(&self, item: &QueueItemId) -> Result<(), QueueError>;

    /// Remove every item not in flight; a copy in flight finishes (Q6). An owner that lists a
    /// part of a run which that run can still print keeps it: only [`remove`](Self::remove),
    /// which names the item, gives such a part up.
    ///
    /// # Errors
    /// [`QueueError::Backend`].
    async fn clear(&self) -> Result<(), QueueError>;

    /// Remove every completed item.
    ///
    /// # Errors
    /// [`QueueError::Backend`].
    async fn clear_done(&self) -> Result<(), QueueError>;

    /// Pause every group after the copy in flight and withdraw every unused release (Q6).
    ///
    /// # Errors
    /// [`QueueError::Backend`].
    async fn pause_all(&self) -> Result<(), QueueError>;

    /// Pause one printer group after its copy in flight (Q6).
    ///
    /// # Errors
    /// [`QueueError::Unsupported`] without `per_printer_pause`.
    async fn pause_group(&self, printer: &PrinterId) -> Result<(), QueueError>;

    /// Make a failed item wait again, keeping the copies already sent (Q16).
    ///
    /// A run is not resumed here: its waiting work would be submitted without a confirmation
    /// token. A run goes on through its printer's [`continue_group`](Self::continue_group) or its
    /// own run control.
    ///
    /// # Errors
    /// [`QueueError::UnknownItem`]; [`QueueError::InvalidState`] when it has not failed or is a
    /// run.
    async fn resume_item(&self, item: &QueueItemId) -> Result<(), QueueError>;

    /// Release the items in `scope`, once, if the queue is still at the confirmed revision
    /// (Q1).
    ///
    /// # Errors
    /// [`QueueError::Backend`].
    async fn print_all(
        &self,
        scope: PrintScope,
        confirmation: ConfirmationToken,
    ) -> Result<ReleaseOutcome, QueueError>;

    /// Continue a paused printer group, if the queue is still at the confirmed revision. On
    /// a `RollChange` pause this is the person's roll confirmation (Q5).
    ///
    /// # Errors
    /// [`QueueError::Backend`].
    async fn continue_group(
        &self,
        printer: &PrinterId,
        confirmation: ConfirmationToken,
    ) -> Result<ReleaseOutcome, QueueError>;

    /// Record that `size` is now loaded on `printer` (the roll the person confirmed, Q5).
    ///
    /// # Errors
    /// [`QueueError::Unsupported`] without `roll_change`.
    async fn note_loaded(&self, printer: &PrinterId, size: MediaSize) -> Result<(), QueueError>;

    /// Subscribe to queue events.
    fn events(&self) -> QueueEvents;
}

/// Native-only queue operations (labels, packs, batches, secrets), an extension of
/// [`PrintQueueContract`]. Each is gated by a capability and returns
/// [`QueueError::Unsupported`] without it. The request and secret types belong to the owner
/// (`reyin-batch`), so they are associated types.
#[async_trait::async_trait(?Send)]
pub trait NativeQueueOps: PrintQueueContract {
    /// A label request (`reyin_batch::queue::LabelRequest`).
    type LabelRequest;
    /// A pack or batch request (plan and start options).
    type RunRequest;
    /// A secret value that is never logged or stored.
    type Secret;

    /// Queue one label document (capability `labels`).
    ///
    /// # Errors
    /// [`QueueError::TooLarge`], [`QueueError::Unsupported`].
    async fn add_label(&self, request: Self::LabelRequest) -> Result<QueueItemId, QueueError>;

    /// Queue a pack or batch run (capability `packs` or `batches`).
    ///
    /// # Errors
    /// [`QueueError::TooLarge`], [`QueueError::Unsupported`].
    async fn add_run(&self, request: Self::RunRequest) -> Result<QueueItemId, QueueError>;

    /// Supply a secret an item waits for (capability `secret_items`).
    ///
    /// # Errors
    /// [`QueueError::UnknownItem`], [`QueueError::InvalidState`].
    async fn supply_secret(
        &self,
        item: &QueueItemId,
        member: &str,
        key: &str,
        value: Self::Secret,
    ) -> Result<(), QueueError>;

    /// Confirm that a secret item may be sent over its transport (capability
    /// `secret_items`).
    ///
    /// # Errors
    /// [`QueueError::UnknownItem`], [`QueueError::InvalidState`].
    async fn confirm_secret_transport(&self, item: &QueueItemId) -> Result<(), QueueError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constructors_build_every_view_type() {
        let p = PrinterId("usb:1".into());
        let id = QueueItemId("q1".into());
        let share = QueueShare::new(p.clone(), 4, QueueItemState::Running).with_sent(1);
        assert_eq!((share.prints, share.sent), (4, 1));
        let item = QueueItem::new(
            id.clone(),
            QueueItemKind::Picture,
            "Shelf",
            QueueItemState::Failed,
        )
        .with_copies(4)
        .with_shares(vec![share])
        .with_failure("printer offline")
        .with_secret(true);
        assert_eq!(item.copies, 4);
        assert_eq!(item.failure.as_deref(), Some("printer offline"));
        assert!(item.secret);
        let g = QueueGroup::new(p, GroupState::Idle, vec![id]);
        assert_eq!(g.items.len(), 1);
        let c = CopiesChange::new()
            .with_counter_gap(true)
            .with_counter_note(CounterNote::AssignedWhenAdded);
        assert!(c.counter_gap && c.counter_note.is_some());
        assert_eq!(CopiesChange::default(), CopiesChange::new());
        assert_eq!(
            QueueTotals::new(QueueRevision(2), 1, 3, 1, 0).pending_prints,
            3
        );
        let caps = QueueCapabilities::none()
            .with_pictures(true)
            .with_roll_change(true);
        assert!(caps.pictures && caps.roll_change && !caps.packs);
    }

    #[test]
    fn picture_job_defaults_to_secret() {
        let job = PictureJob::new(
            Bytes::from_static(b"png"),
            MediaSize {
                width: Um(1000),
                length: None,
            },
            Dpi { x: 203, y: 203 },
            1,
            "t",
            PrinterId("p".into()),
        );
        assert!(job.contains_secrets);
        assert!(!job.clone().with_contains_secrets(false).contains_secrets);
        let mut v = serde_json::to_value(&job).expect("serializes");
        v.as_object_mut().expect("object").remove("containsSecrets");
        let back: PictureJob = serde_json::from_value(v).expect("deserializes");
        assert!(back.contains_secrets, "absent means memory-only");
    }

    fn range(min: i32, max: i32) -> IntRange {
        IntRange {
            min,
            max,
            default: 0,
        }
    }

    /// The rules of the editor's real-printer path, case by case.
    #[test]
    fn resolve_table() {
        type Row = (
            PrintAdjust,
            Option<IntRange>,
            Option<IntRange>,
            (Option<i32>, Option<i32>, Option<i32>),
        );
        let a = PrintAdjust::new;
        let cases: &[Row] = &[
            // No ranges: nothing is sent.
            (a(3000, 3000, 2000), None, None, (None, None, None)),
            // Zero: left out.
            (
                a(0, 0, 0),
                Some(range(0, 10_000)),
                Some(range(0, 10_000)),
                (None, None, None),
            ),
            // In range.
            (
                a(3000, 3000, 2000),
                Some(range(0, 10_000)),
                Some(range(0, 10_000)),
                (Some(3000), Some(3000), Some(2000)),
            ),
            // Above max: clamped.
            (
                a(20_000, 20_000, 20_000),
                Some(range(0, 10_000)),
                Some(range(0, 10_000)),
                (Some(10_000), Some(10_000), Some(10_000)),
            ),
            // Negative: feed kept only above zero; shifts clamped to min.
            (
                a(-2000, -2000, 0),
                Some(range(0, 10_000)),
                Some(range(0, 10_000)),
                (None, Some(0), None),
            ),
            (
                a(-2000, -2000, -500),
                Some(range(-5000, 5000)),
                Some(range(-5000, 5000)),
                (None, Some(-2000), Some(-500)),
            ),
            // Below min: raised to min.
            (
                a(500, 200, 300),
                Some(range(1000, 5000)),
                Some(range(1000, 5000)),
                (Some(1000), Some(1000), Some(1000)),
            ),
            // A zero shift stays out even when min > 0.
            (
                a(0, 0, 0),
                Some(range(1000, 5000)),
                Some(range(1000, 5000)),
                (Some(1000), None, None),
            ),
            // max < min: clamped to min.
            (
                a(9000, 9000, -9000),
                Some(range(3000, 1000)),
                Some(range(3000, 1000)),
                (Some(3000), Some(3000), Some(3000)),
            ),
            // Only one range present.
            (
                a(3000, 3000, 2000),
                Some(range(0, 10_000)),
                None,
                (Some(3000), None, None),
            ),
            (
                a(3000, 3000, 2000),
                None,
                Some(range(0, 10_000)),
                (None, Some(3000), Some(2000)),
            ),
        ];
        for (i, (adj, tear, off, want)) in cases.iter().enumerate() {
            let got = adj.resolve(*tear, *off);
            let got = (
                got.tear_offset.map(|u| u.0),
                got.media_left_offset.map(|u| u.0),
                got.media_top_offset.map(|u| u.0),
            );
            assert_eq!(got, *want, "case {i}");
        }
    }

    #[test]
    fn apply_fills_print_options() {
        let mut o = PrintOptions {
            tear_offset: Some(Um(1)),
            ..Default::default()
        };
        PrintAdjust::new(0, 500, 0)
            .resolve(None, Some(range(0, 1000)))
            .apply_to(&mut o);
        assert_eq!(o.tear_offset, None);
        assert_eq!(o.media_left_offset, Some(Um(500)));
        assert_eq!(o.media_top_offset, None);
    }

    #[test]
    fn missing_capabilities_listed() {
        assert!(QueueCapabilities::all().missing().is_empty());
        let web = QueueCapabilities {
            pictures: true,
            per_printer_pause: true,
            roll_change: true,
            ..Default::default()
        };
        assert_eq!(
            web.missing(),
            [
                "labels",
                "packs",
                "batches",
                "crash_recovery",
                "secret_items",
                "counters",
                "confirm_native"
            ]
        );
    }

    fn round_trip<T>(v: &T)
    where
        T: Serialize + for<'de> Deserialize<'de> + PartialEq + fmt::Debug,
    {
        let json = serde_json::to_string(v).expect("serializes");
        let back: T = serde_json::from_str(&json).expect("deserializes");
        assert_eq!(&back, v, "{json}");
    }

    #[test]
    fn serde_round_trips() {
        let id = QueueItemId("q1".into());
        let p = PrinterId("usb:1".into());
        let size = MediaSize {
            width: Um::from_mm(50),
            length: Some(Um::from_mm(30)),
        };
        round_trip(&id);
        for k in [
            QueueItemKind::Picture,
            QueueItemKind::Label,
            QueueItemKind::Pack,
            QueueItemKind::Batch,
        ] {
            round_trip(&k);
        }
        for pause in [
            GroupPause::User,
            GroupPause::Error,
            GroupPause::RollChange {
                item: id.clone(),
                size,
            },
            GroupPause::NeedsSecret { item: id.clone() },
        ] {
            round_trip(&GroupState::Paused { pause });
        }
        round_trip(&GroupState::Idle);
        round_trip(&GroupState::Running);
        round_trip(&PrintScope::All);
        round_trip(&PrintScope::Printer(p.clone()));
        round_trip(&ConfirmationToken::new(QueueRevision(7)));
        round_trip(&ReleaseOutcome::Changed);
        round_trip(&CopiesChange {
            counter_gap: true,
            counter_note: Some(CounterNote::AssignedWhenAdded),
        });
        round_trip(&QueueEvent::Resync);
        let share = QueueShare {
            printer: p.clone(),
            prints: 4,
            sent: 1,
            state: QueueItemState::Running,
        };
        round_trip(&QueueItem {
            id: id.clone(),
            kind: QueueItemKind::Picture,
            title: "Shelf".into(),
            copies: 4,
            shares: vec![share],
            state: QueueItemState::Failed,
            failure: Some("printer offline".into()),
            secret: false,
        });
        round_trip(&QueueGroup {
            printer: p.clone(),
            state: GroupState::Running,
            items: vec![id.clone()],
        });
        round_trip(&QueueTotals {
            revision: QueueRevision(3),
            items: 1,
            pending_prints: 3,
            sent_prints: 1,
            failed: 0,
        });
        round_trip(&QueueEvent::QueueChanged {
            items: 1,
            revision: QueueRevision(3),
        });
        round_trip(&QueueEvent::GroupStateChanged { printer: p.clone() });
        round_trip(&QueueEvent::CopySent {
            item: id.clone(),
            printer: p.clone(),
            sent: 2,
        });
        round_trip(&QueueError::TooLarge {
            limit: QueueLimit::Items,
        });
        round_trip(&QueueError::CopiesBelowSent { asked: 1, sent: 2 });
        round_trip(&PrintAdjust::new(3000, -500, 0));
        round_trip(&QueueCapabilities::all());
        round_trip(
            &PictureJob::new(
                Bytes::from_static(b"\x89PNG"),
                size,
                Dpi { x: 203, y: 203 },
                2,
                "Shelf",
                p,
            )
            .with_adjust(PrintAdjust::new(1, 2, 3)),
        );
    }
}
