//! The print queue (the queue section of the label-pack specification): a view and a small service over journaled state.
//!
//! The queue is the ending of three flows: a single label ("Add to queue"), a batch and a pack
//! run. This slice wires **labels and pack runs**; a plain batch is not queued here (the batch
//! service that would own its runner does not exist yet, so [`QueueKind::Batch`] is listed for
//! the API but [`QueueService::add`] takes a pack plan only).
//!
//! * A label is a core job submitted **held**; its counters and copies are resolved and
//!   committed at that moment.
//! * A pack run is started `Pending` (nothing submitted) with a `queue_seq`. A pack
//!   with a secret (a prompt or a Secret column) is held **in this process only**, as its plan:
//!   nothing of it is journaled, so after a restart it is gone.
//! * Order is the `queue_seq` of the journal. [`QueueService::print_all`] releases items in
//!   order: an item is released when every earlier item that shares one of its printers has
//!   ended on it. Each printer is a group with a state of its own: `Running` or
//!   `Paused(reason)`.
//!
//! # The print queue contract (D2)
//!
//! On native builds this service is the one owner of the print queue: it implements
//! [`reyin_model::queue::PrintQueueContract`] and [`reyin_model::queue::NativeQueueOps`]
//! (module `contract`). Behaviours Q1 to Q19 are tested by the shared conformance suite
//! (`reyin-queue-conformance`) in `tests/conformance.rs`.
//!
//! * A revision rises, inside the lock, on every change visible in `list` or `groups`
//!   except the progress of released shares; a confirmed `print_all` or `continue_group`
//!   compares the token and releases under the same lock (Q1, Q15).
//! * Picture items ([`QueueService::add_picture_item`]) need a store
//!   ([`QueueService::set_picture_store`]). They are submitted only at release, as
//!   `Document::Bytes { Png }`, with their raw `PrintAdjust` resolved then against the
//!   printer's reported tear and media-offset ranges (Q10). A printer problem ends the
//!   submission: the picture fails with a reason and keeps the copies sent; a confirmed
//!   `print_all` retries it with the copies left (Q16).
//! * Picture limits: 2 MiB each, 3 MiB waiting in all, 100 waiting, 1 to 99 copies.
//! * A picture with secrets lives in memory only and expires like a secret label.
//!
//! # Time
//!
//! Expiry of secrets takes the clock as an argument ([`QueueService::pump_at`]) so a
//! caller, and a test, decide what "now" is; [`QueueService::pump`] uses `Instant::now()`.
//!
//! # Decisions taken on ambiguous points
//!
//! * `set_copies` works for a label added **in this process** (the request is kept in memory
//!   to be submitted again); after a restart a label item can be removed or released, not
//!   edited. A secret label never keeps its request beyond what the job needs: it is not
//!   editable either.
//! * `move_item` writes the new `queue_seq` of each moved item one after another (core's
//!   `set_queue_seq` is per item), not in one transaction; a crash in between leaves an order
//!   that is a valid permutation with at most duplicate positions, which `list` orders by
//!   creation time.
//! * A held label job whose media is not known after a restart is treated as needing a roll
//!   confirmation when it follows another item on its printer (unknown is not equal).
//! * An item that ended with a failure sets its printer group `Paused(Error)` until
//!   [`QueueService::resume_group`], which acknowledges it; later items for that printer wait.
//! * A secret label job that waited paused or held for 15 minutes, or was never released in that
//!   time, is canceled and shown as `AwaitingSecret`; it must be added again (a label carries no
//!   way to take the value anew).
//! * Every held secret expires: a queued secret label from the moment it is added, a supplied
//!   prompt value from the moment the first value arrives (a later prompt does not extend it),
//!   and a pending or paused secret run. The values are overwritten.
//! * A label added without a proof that a person typed its values is submitted untrusted
//!   (raw elements and drivers that have not passed the hostile-value test set are refused).
//! * A secret pack that cannot start when its turn comes fails alone and its secrets are
//!   forgotten; the link confirmation is never remembered: after an expiry or a refusal the
//!   person confirms again with [`QueueService::confirm_secret_transport`].
//! * A printer problem that pauses an item (media out, cover open) takes the same path as a
//!   failure: its printer group waits for a person.
//!
//! # Not done
//!
//! * Plain batch items in the queue, and `move_item` in one journal transaction.
//! * After a restart a recovered label item has no request, label size, record count or counter
//!   note, and `set_copies` is refused for it.
//! * A queue-level limit on the spool bytes of a pack at `add` (it is counted as 0).
//! * Retrying a failed label or run through `print_all` (Q16 is done for pictures; a run
//!   resumes through its printer's confirmed Continue or the pack's own retry, never through
//!   `resume_item`, and a label is added again). `sent` of a run is its prints once it
//!   completes, 0 before.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use bytes::Bytes;

use reyin_core::{Document, JobOrigin, JobState, Manager, PauseReason, QueueItem as CoreItem};
use reyin_core::{SubmitRequest, ValueSource};
use reyin_data::Record;
use reyin_data::pack::SecretText;
use reyin_model::document::DocumentFormat;
use reyin_model::ids::{JobId, PrinterId};
use reyin_model::label::LabelDocument;
use reyin_model::media::MediaSize;
use reyin_model::options::PrintOptions;
use reyin_model::queue::{PictureJob, PrintAdjust, QueueItemId};
use reyin_model::units::Dpi;
use reyin_templates::Engine;
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, broadcast};

use crate::pack::PackPlan;
use crate::pack_run::{PackRun, PackRuns, PrinterShare, SECRET_EXPIRY, plan_shares};
use crate::{
    BatchConfig, BatchError, BatchState, CorePlanHost, EditorTypedProof, LocalUser, OriginKind,
    PlanOrigin, StartMode, StartOptions,
};

mod contract;
pub use contract::RunRequest;

/// The queue limits (section 11).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct QueueLimits {
    /// Items waiting or running (`queue-items`).
    pub items: usize,
    /// Pending prints in all (`queue-prints`).
    pub prints: u64,
    /// Pending spool bytes (`queue-spool`).
    pub spool: u64,
}

impl Default for QueueLimits {
    fn default() -> Self {
        Self {
            items: 500,
            prints: 200_000,
            spool: 1 << 30,
        }
    }
}

impl QueueLimits {
    /// Limits with the given values.
    pub fn new(items: usize, prints: u64, spool: u64) -> Self {
        Self {
            items,
            prints,
            spool,
        }
    }
}

/// Picture limits, the same as the editor's web queue (Q8): 2 MiB per picture.
pub const PICTURE_MAX_BYTES: usize = 2 << 20;
/// Picture limits: 3 MiB of picture bytes waiting in all.
pub const PICTURE_MAX_TOTAL_BYTES: usize = 3 << 20;
/// Picture limits: 100 picture items waiting.
pub const PICTURE_MAX_ITEMS: usize = 100;
/// Picture limits: copies of one picture, 1 to 99.
pub const PICTURE_COPIES: std::ops::RangeInclusive<u32> = 1..=99;

/// The core job title of a picture submission, followed by the item's ULID. Never a value.
pub const PICTURE_JOB_TITLE: &str = "Queue picture ";

/// The file in the picture store that holds the reserved revision.
const REVISION_FILE: &str = "revision";
/// Revisions reserved at a time: a restart starts above the reservation.
const REVISION_RESERVE: u64 = 1 << 20;

/// The most runs a queue lets run at once (the active-run limit of a batch).
const MAX_RUNNING_RUNS: usize = 8;

/// The identifier of a queue item.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ItemId(String);

impl ItemId {
    /// The text form.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ItemId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<ItemId> for QueueItemId {
    fn from(id: ItemId) -> Self {
        QueueItemId(id.0)
    }
}

impl From<&ItemId> for QueueItemId {
    fn from(id: &ItemId) -> Self {
        QueueItemId(id.0.clone())
    }
}

impl From<QueueItemId> for ItemId {
    fn from(id: QueueItemId) -> Self {
        ItemId(id.0)
    }
}

impl From<&QueueItemId> for ItemId {
    fn from(id: &QueueItemId) -> Self {
        ItemId(id.0.clone())
    }
}

/// What kind of item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum QueueKind {
    /// One label (a held core job).
    Label,
    /// A batch (not wired yet).
    Batch,
    /// A pack run.
    Pack,
    /// A rendered picture (PNG), sent at release with its adjustments resolved then.
    Picture,
}

/// The state of an item or of its share on one printer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ItemState {
    /// Waiting for its turn.
    Pending,
    /// Waits for a person to type a secret.
    AwaitingSecret,
    /// Printing.
    Running,
    /// Stopped (a printer problem, a restart, a person).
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

impl ItemState {
    fn ended(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Canceled)
    }

    pub(crate) fn started(self) -> bool {
        !matches!(
            self,
            Self::Pending | Self::AwaitingSecret | Self::NotResumable
        )
    }
}

/// The note on counters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CounterNote {
    /// A label: counter values were assigned when it was added.
    AssignedWhenAdded,
    /// A batch or pack: counter values are assigned when a chunk is printed.
    AssignedWhenPrinting,
}

/// What one printer takes from an item.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct QueueShare {
    /// The printer.
    pub printer: PrinterId,
    /// Prints on it.
    pub prints: u64,
    /// Prints already sent to it (Q7). Exact for pictures and labels; a run counts its
    /// prints as sent when it completes.
    pub sent: u64,
    /// The state of the item on this printer.
    pub state: ItemState,
}

/// One item of the queue. Ids and counts only: never a value.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct QueueItem {
    /// The item.
    pub id: ItemId,
    /// Its kind.
    pub kind: QueueKind,
    /// The title (never derived from a value).
    pub title: String,
    /// Per printer shares.
    pub shares: Vec<QueueShare>,
    /// Prints in all.
    pub prints: u64,
    /// Copies asked for (pictures and labels; 1 for runs).
    pub copies: u32,
    /// Prints already sent, over every printer.
    pub sent: u64,
    /// Why it failed, when it did: a short reason with no value (Q18).
    pub failure: Option<String>,
    /// The state.
    pub state: ItemState,
    /// The counter note, when a template has a counter.
    pub counter_note: Option<CounterNote>,
    /// A secret is involved: the item lives in this process only.
    pub secret: bool,
    /// The item is a part of a run or batch that a restart left waiting.
    pub part: Option<RunPart>,
}

/// A part (a chunk job) of a run that a restart left waiting, listed because no pack run loaded
/// by the queue owns it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct RunPart {
    /// What may still become of it.
    pub fate: PartFate,
    /// It cannot be resumed and stopped in the middle, so its printer prints nothing else until
    /// the item is removed (or core stops keeping the job, after 24 hours).
    pub holds_printer: bool,
}

/// What may still become of a [`RunPart`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PartFate {
    /// It belongs to a sound, unfinished plain batch: the queue may print it, and so may the
    /// batch when a person resumes that.
    Printable,
    /// Its run could not be read at this start, which proves nothing: a later start may load it.
    MayRecover,
    /// Nothing sends it again: its run ended, is being stopped, its record is gone, its files
    /// cannot be trusted or its values were never stored; or the job itself, or an earlier part
    /// of its batch on its printer, waited 24 hours, and core no longer resumes that.
    Lost,
}

/// Core held this job because it waited for a person for 24 hours. Core no longer resumes it, and
/// releasing it would start it again at its first label, so labels that already printed would
/// print twice without a word: the queue never releases it.
fn expired(job: &reyin_core::JobInfo) -> bool {
    job.state == JobState::Held && matches!(job.pause_reason, Some(PauseReason::Expired))
}

impl RunPart {
    /// The queue never prints it: its item is `NotResumable`.
    fn stranded(self) -> bool {
        self.fate != PartFate::Printable
    }
}

/// Why a printer group is paused.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GroupPause {
    /// A person paused the queue.
    User,
    /// An item failed on the printer.
    Error,
    /// The next item needs another label size: load the roll and confirm.
    MediaChange {
        /// The item that waits.
        item: ItemId,
        /// The label size to load.
        size: MediaSize,
    },
    /// The next item waits for a secret a person has to type.
    NeedsSecret {
        /// The item that waits.
        item: ItemId,
    },
}

/// The state of a printer group.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum GroupState {
    /// Items for this printer are released in turn.
    Running,
    /// Nothing is released for this printer until a person acts.
    Paused(GroupPause),
}

/// The items of one printer.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct QueueGroup {
    /// The printer.
    pub printer: PrinterId,
    /// The group state.
    pub state: GroupState,
    /// Its items, in order, each with its share on this printer.
    pub items: Vec<(ItemId, QueueShare)>,
}

/// What `print_all` covers.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PrintScope {
    /// Every printer.
    All,
    /// One printer.
    Printer(PrinterId),
}

/// What a confirmed release did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ReleaseOutcome {
    /// The queue was what the person was shown: its items in scope were released, once.
    Released,
    /// The queue changed after the person was shown it: nothing was released.
    Changed,
}

/// What `set_copies` did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CopiesChange {
    /// The template has a counter: the values the canceled job used are not returned, so the
    /// counter shows a gap. The confirmation says so.
    pub counter_gap: bool,
}

/// Queue events: ids and counts only.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum QueueEvent {
    /// The list changed.
    QueueChanged {
        /// Items now.
        items: usize,
    },
    /// A printer group changed state.
    GroupStateChanged {
        /// The printer.
        printer: PrinterId,
    },
    /// Copies of an item were sent.
    CopySent {
        /// The item.
        item: ItemId,
        /// The printer.
        printer: PrinterId,
        /// Copies sent so far on that printer.
        sent: u64,
    },
}

/// A label to queue.
#[non_exhaustive]
pub struct LabelRequest {
    /// The printer.
    pub printer: PrinterId,
    /// The template.
    pub label: LabelDocument,
    /// The records; empty for a label without data.
    pub data: Vec<Record>,
    /// Print options (`copies` is the item's copies).
    pub options: PrintOptions,
    /// The title (never derived from a value).
    pub title: String,
    /// The label holds Secret values: the job lives in memory only.
    pub contains_secrets: bool,
    /// A person typed the values (a sealed proof was given): only then are they trusted.
    trusted: bool,
    /// Where the values came from, for core.
    source: ValueSource,
}

impl LabelRequest {
    /// A request for one label.
    pub fn new(printer: PrinterId, label: LabelDocument, title: impl Into<String>) -> Self {
        Self {
            printer,
            label,
            data: Vec::new(),
            options: PrintOptions::default(),
            title: title.into(),
            contains_secrets: false,
            trusted: false,
            source: ValueSource::unattended(),
        }
    }

    /// The values were typed by a person in the editor: the proof is consumed. Without it the
    /// values are untrusted, as every value from a file, a flow or a web hook is: core then
    /// refuses raw printer-command elements and printers whose driver has not passed the
    /// hostile-value test set.
    #[must_use]
    pub fn typed_by_person(mut self, proof: EditorTypedProof) -> Self {
        let _origin = PlanOrigin::editor_typed(proof);
        self.trusted = true;
        self
    }

    /// The label was started by a person from a local file: core then also prints it on a
    /// driver that has not passed the test set, in its escape-only profile. The values stay
    /// untrusted.
    #[must_use]
    pub fn started_by(mut self, user: &LocalUser) -> Self {
        self.source = user.value_source();
        self
    }
}

impl Drop for LabelRequest {
    fn drop(&mut self) {
        // A label with secrets overwrites its values when the request goes away.
        if self.contains_secrets {
            for r in &mut self.data {
                crate::wipe::wipe_record(r);
            }
        }
    }
}

impl fmt::Debug for LabelRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LabelRequest")
            .field("printer", &self.printer)
            .finish_non_exhaustive()
    }
}

enum Body {
    Label {
        job: JobId,
        printer: PrinterId,
        copies: u32,
        records: u32,
        size: Option<MediaSize>,
        counter: bool,
        /// The request, kept for `set_copies` (not for a secret label).
        request: Option<Box<LabelRequest>>,
        /// Released to core (no longer held).
        released: bool,
        /// A chunk job of a run the queue did not load. A stranded one is never released from
        /// here, only removed (which cancels it).
        part: Option<RunPart>,
    },
    Picture(Box<Picture>),
    Pack {
        run: PackRun,
    },
    SecretPack {
        plan: Box<PlanSlot>,
        opts: StartOptions,
        supplied_at: Option<Instant>,
        run: Option<PackRun>,
        shares: Vec<PrinterShare>,
        counter: bool,
    },
}

/// A queued picture. Stored (PNG plus a small JSON record) when it holds no secret; a
/// secret picture lives in memory only and expires.
struct Picture {
    png: Bytes,
    media: MediaSize,
    dpi: Dpi,
    copies: u32,
    printer: PrinterId,
    adjust: PrintAdjust,
    /// Copies sent by earlier, ended submissions (Q16 keeps them).
    sent_before: u64,
    /// Copies the current submission has sent.
    sent_now: u64,
    /// The core job of the current submission.
    job: Option<JobId>,
    /// Every copy was sent.
    done: bool,
    /// A secret picture that waited too long: its bytes are gone, it must be added again.
    expired: bool,
    /// The file stem in the picture store, when stored.
    stored: Option<String>,
}

impl Picture {
    fn sent(&self) -> u64 {
        self.sent_before + self.sent_now
    }
}

/// The stored record of a picture (never a value: the picture is a rendered image).
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PictureRecord {
    title: String,
    media: MediaSize,
    dpi: Dpi,
    copies: u32,
    printer: PrinterId,
    adjust: PrintAdjust,
    sent: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    submission_baseline: Option<u64>,
    seq: i64,
    job: Option<JobId>,
    failure: Option<String>,
}

/// A stored picture as read: stem, record bytes, PNG bytes.
type StoredFiles = (String, Vec<u8>, Vec<u8>);

/// Run blocking file work off the async worker threads. Callers await it while they hold
/// the queue lock, so the order of writes is the order of changes. The lock is held on
/// purpose during the write and its fsyncs: queue calls wait for the disk (milliseconds per
/// picture record), never for a write that could land out of order.
async fn fs<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(f).await.ok()
}

/// Write `bytes` to `path` durably: a private temporary file (`{name}.tmp`, mode 0600),
/// synced, renamed over `path`, then the directory synced.
fn write_atomic(dir: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let tmp = dir.join(format!("{name}.tmp"));
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    let mut f = o.open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&tmp, path)?;
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}

/// A plan with its drop: the plan overwrites its records when dropped.
struct PlanSlot(PackPlan);

struct Item {
    id: ItemId,
    seq: i64,
    title: String,
    body: Body,
    prints: u64,
    spool: u64,
    /// The state, as of the last refresh.
    state: ItemState,
    /// Since when a secret job or run has waited on a person.
    waiting_since: Option<Instant>,
    /// A failed item the person acknowledged with `resume_group`.
    failure_acked: bool,
    /// Released by `print_all` and not canceled.
    released: bool,
    /// A secret is involved: the item lives in this process only.
    secret: bool,
    /// A secret pack that could not start when released: it stays failed, alone.
    blocked: bool,
    /// The item is paused because of a printer problem (media out, cover open, offline).
    printer_problem: bool,
    /// The printers the person released this item on (a confirmed Print all or Continue
    /// that listed it). The item is released only when every one of its printers is here;
    /// an item added later starts empty, so it waits for its own confirmation.
    armed: BTreeSet<PrinterId>,
    /// Why the item failed, when it did (a short reason, no value; Q18).
    failure: Option<String>,
    /// Labels sent by a label item's job.
    label_sent: u64,
}

impl Item {
    fn part(&self) -> Option<RunPart> {
        match &self.body {
            Body::Label { part, .. } => *part,
            _ => None,
        }
    }

    /// The labels of a part can still come from its own run or batch, which Clear would cut
    /// short without saying so.
    fn kept_by_clear(&self) -> bool {
        !self.state.ended() && self.part().is_some_and(|p| p.fate != PartFate::Lost)
    }
}

#[derive(Default)]
struct Group {
    pause: Option<GroupPause>,
    /// The size of the last item released on the printer (a roll the person confirmed).
    last_media: Option<Option<MediaSize>>,
}

struct State {
    items: Vec<Item>,
    next_seq: i64,
    next_id: u64,
    groups: BTreeMap<PrinterId, Group>,
    limits: QueueLimits,
    /// The queue revision (Q1, Q15): raised by [`QueueService::touch`] inside the lock on
    /// every change visible in `list` or `groups`, except the progress of released shares.
    revision: u64,
    /// The revision reserved in the store: a restart starts above it. Reaching it writes a
    /// new reservation.
    reserved: u64,
}

struct Inner {
    manager: Manager,
    runs: PackRuns,
    state: Mutex<State>,
    events: broadcast::Sender<QueueEvent>,
    /// The contract's events (`PrintQueueContract::events`).
    contract_events: broadcast::Sender<reyin_model::queue::QueueEvent>,
    /// Where pictures without secrets are stored (set once, before `recover`).
    picture_store: OnceLock<PathBuf>,
    /// `recover` ran: the store can no longer be set.
    recovered: std::sync::atomic::AtomicBool,
}

/// The print queue service.
#[derive(Clone)]
pub struct QueueService {
    inner: Arc<Inner>,
}

impl fmt::Debug for QueueService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QueueService").finish_non_exhaustive()
    }
}

fn media_known_differs(prev: Option<MediaSize>, next: Option<MediaSize>) -> bool {
    // Unknown is not equal (see the module notes).
    match (prev, next) {
        (Some(a), Some(b)) => a != b,
        _ => true,
    }
}

impl QueueService {
    /// A queue over `manager` with the default limits.
    ///
    /// # Errors
    /// `InvalidSpec` for a bad `config`.
    pub fn new(manager: &Manager, config: BatchConfig) -> Result<Self, BatchError> {
        Self::with_runs(manager, PackRuns::new(manager, config)?)
    }

    /// A queue over `manager` and an existing run service (for a link probe or a person's
    /// start).
    ///
    /// # Errors
    /// None today.
    pub fn with_runs(manager: &Manager, runs: PackRuns) -> Result<Self, BatchError> {
        let clock = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(1, |d| u64::try_from(d.as_micros()).unwrap_or(u64::MAX / 4));
        Self::with_runs_at(manager, runs, clock)
    }

    /// As [`with_runs`](Self::with_runs) with the clock (microseconds) the first revision is
    /// taken from, for a test of a clock that moves backwards.
    #[cfg(any(test, feature = "test-util"))]
    pub fn with_runs_at_clock(
        manager: &Manager,
        runs: PackRuns,
        clock_micros: u64,
    ) -> Result<Self, BatchError> {
        Self::with_runs_at(manager, runs, clock_micros)
    }

    fn with_runs_at(
        manager: &Manager,
        runs: PackRuns,
        clock_micros: u64,
    ) -> Result<Self, BatchError> {
        let (events, _) = broadcast::channel(64);
        let (contract_events, _) = broadcast::channel(64);
        Ok(Self {
            inner: Arc::new(Inner {
                manager: manager.clone(),
                runs,
                state: Mutex::new(State {
                    items: Vec::new(),
                    next_seq: 1,
                    next_id: 1,
                    groups: BTreeMap::new(),
                    limits: QueueLimits::default(),
                    // Starts at the clock (microseconds); `recover` raises it above the
                    // revision the store reserved, so a token from before a restart is
                    // refused even when the clock moved backwards (Q15).
                    revision: clock_micros,
                    reserved: u64::MAX,
                }),
                events,
                contract_events,
                picture_store: OnceLock::new(),
                recovered: std::sync::atomic::AtomicBool::new(false),
            }),
        })
    }

    /// The same queue with other limits (before any item is added).
    pub async fn set_limits(&self, limits: QueueLimits) {
        let mut st = self.inner.state.lock().await;
        st.limits = limits;
        self.touch(&mut st);
    }

    /// Store pictures without secrets in `dir` (a PNG and a small JSON record each), so
    /// they survive a restart. Set it once, before [`recover`](Self::recover). Without a
    /// store the queue does not take pictures (`capabilities().pictures` is false).
    ///
    /// # Errors
    /// `Store` when the directory cannot be made (it is made with mode 0700); `InvalidSpec`
    /// (`picture-store`) when a store is already set or [`recover`](Self::recover) ran.
    pub fn set_picture_store(&self, dir: impl Into<PathBuf>) -> Result<(), BatchError> {
        let dir = dir.into();
        if self
            .inner
            .recovered
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            // Pictures stored there would not be recovered.
            return Err(BatchError::InvalidSpec {
                field: "picture-store",
            });
        }
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            b.mode(0o700);
        }
        b.create(&dir)
            .map_err(|e| BatchError::Store(e.kind().to_string()))?;
        self.inner
            .picture_store
            .set(dir)
            .map_err(|_| BatchError::InvalidSpec {
                field: "picture-store",
            })
    }

    /// The current revision (the value a confirmation token must carry).
    pub async fn revision(&self) -> u64 {
        self.inner.state.lock().await.revision
    }

    /// Raise the revision; called inside the lock on every visible change (Q1, Q15).
    fn touch(&self, st: &mut State) {
        st.revision += 1;
        if st.revision >= st.reserved {
            // Rare (once per `REVISION_RESERVE` changes): a short synchronous write.
            st.reserved = st.revision + REVISION_RESERVE;
            if let Some(dir) = self.inner.picture_store.get() {
                let _ = write_atomic(
                    dir,
                    &dir.join(REVISION_FILE),
                    st.reserved.to_string().as_bytes(),
                );
            }
        }
        let _ = self
            .inner
            .contract_events
            .send(reyin_model::queue::QueueEvent::QueueChanged {
                items: st.items.len(),
                revision: reyin_model::queue::QueueRevision(st.revision),
            });
    }

    /// The run service behind the queue.
    pub fn runs(&self) -> &PackRuns {
        &self.inner.runs
    }

    /// Queue events.
    pub fn events(&self) -> broadcast::Receiver<QueueEvent> {
        self.inner.events.subscribe()
    }

    fn emit(&self, e: QueueEvent) {
        use reyin_model::queue::QueueEvent as C;
        let c = match &e {
            QueueEvent::GroupStateChanged { printer } => Some(C::GroupStateChanged {
                printer: printer.clone(),
            }),
            QueueEvent::CopySent {
                item,
                printer,
                sent,
            } => Some(C::CopySent {
                item: item.into(),
                printer: printer.clone(),
                sent: *sent,
            }),
            // The contract's `QueueChanged` comes from `touch`, with the revision.
            QueueEvent::QueueChanged { .. } => None,
        };
        if let Some(c) = c {
            let _ = self.inner.contract_events.send(c);
        }
        let _ = self.inner.events.send(e);
    }

    // ---- restart --------------------------------------------------------------------

    /// Rebuild the queue after a restart: the pack runs the journal holds (`PackRuns::recover`)
    /// and the held jobs. A held job whose secret was not kept, whose run sends nothing again
    /// ([`PartFate`]), or that waited 24 hours so that core no longer resumes it (releasing it
    /// would print its first labels again), is `NotResumable`; so is a later part of the same
    /// batch on the same printer, which would print after the labels the expired part never
    /// sent. Call it once at start, before or after the recovery of plain batches
    /// ([`CoreStore::recover`](crate::CoreStore::recover)): the order does not change what can
    /// print.
    ///
    /// # Errors
    /// Journal errors.
    pub async fn recover(&self) -> Result<(), BatchError> {
        self.inner
            .recovered
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let rec = self.inner.runs.recover().await?;
        // Pictures first: a picture's own job (in flight at the crash) is ended here, so it
        // never comes back as a held label.
        let pictures = self.load_pictures().await?;
        let picture_jobs: BTreeSet<JobId> = pictures.iter().filter_map(|(_, j, _)| *j).collect();
        let held = self
            .inner
            .manager
            .held_jobs()
            .await
            .map_err(BatchError::Core)?;
        // A run loaded here is listed once, as its pack item: core may hold one of its chunk
        // jobs since the restart, and that job is part of the run, not an item of its own.
        // Held chunk jobs of sound plain batches stay listed, so they remain reachable. Any
        // other chunk job of a run that is not loaded is listed as an item that cannot be
        // resumed, held or paused: the run sends nothing, so Print all must not either, but
        // Remove still cancels it.
        let loaded: BTreeSet<String> = rec.loaded.iter().map(|r| r.id().to_string()).collect();
        let paused = self
            .inner
            .manager
            .jobs(reyin_core::JobFilter {
                states: vec![JobState::Paused],
                limit: 500,
                ..Default::default()
            })
            .await
            .map_err(BatchError::Core)?;
        // At a restart core gives every job whose values are gone this reason.
        let values_lost: BTreeSet<&str> = held
            .iter()
            .filter(|job| matches!(job.pause_reason, Some(PauseReason::SecretsNotRetained)))
            .filter_map(|job| match &job.origin {
                JobOrigin::Batch { batch, .. } => Some(batch.as_str()),
                _ => None,
            })
            .collect();
        let mut fates: BTreeMap<String, PartFate> = BTreeMap::new();
        for job in held.iter().chain(&paused) {
            if let JobOrigin::Batch { batch, .. } = &job.origin
                && !loaded.contains(batch)
                && !fates.contains_key(batch)
            {
                let lost = values_lost.contains(batch.as_str());
                let fate = self.inner.runs.part_fate(batch, lost).await;
                fates.insert(batch.clone(), fate);
            }
        }
        // The first expired chunk of each batch on each printer. Its batch sends nothing after it
        // there (those labels would follow a gap only a person can fill), so a later chunk of
        // that printer is not printed from here either.
        let mut first_expired: BTreeMap<(String, PrinterId), u32> = BTreeMap::new();
        for job in held.iter().filter(|job| expired(job)) {
            if let JobOrigin::Batch { batch, chunk } = &job.origin {
                let key = (batch.clone(), job.printer.clone());
                let first = first_expired.entry(key).or_insert(*chunk);
                *first = (*first).min(*chunk);
            }
        }
        let part_of = |job: &reyin_core::JobInfo| {
            let JobOrigin::Batch { batch, chunk } = &job.origin else {
                return None;
            };
            let fate = *fates.get(batch)?;
            // Neither the queue nor its batch sends an expired part again, nor one behind it.
            let behind = first_expired
                .get(&(batch.clone(), job.printer.clone()))
                .is_some_and(|first| first <= chunk);
            let fate = if behind { PartFate::Lost } else { fate };
            Some(RunPart {
                fate,
                holds_printer: fate != PartFate::Printable && job.state == JobState::Paused,
            })
        };
        let held: Vec<reyin_core::JobInfo> = held
            .into_iter()
            .chain(
                paused
                    .into_iter()
                    .filter(|j| part_of(j).is_some_and(RunPart::stranded)),
            )
            .collect();
        let mut st = self.inner.state.lock().await;
        if let Some(dir) = self.inner.picture_store.get() {
            let (d, path) = (dir.clone(), dir.join(REVISION_FILE));
            let stored = fs(move || std::fs::read_to_string(&path))
                .await
                .and_then(Result::ok)
                .and_then(|t| t.trim().parse::<u64>().ok())
                .unwrap_or(0);
            st.revision = st.revision.max(stored.saturating_add(1));
            st.reserved = st.revision + REVISION_RESERVE;
            let bytes = st.reserved.to_string().into_bytes();
            let path = d.join(REVISION_FILE);
            let wrote = fs(move || write_atomic(&d, &path, &bytes).is_ok()).await;
            if wrote != Some(true) {
                return Err(BatchError::Store("revision".into()));
            }
        }
        let mut found: Vec<(i64, Item)> = pictures.into_iter().map(|(s, _, i)| (s, i)).collect();
        for run in rec.loaded {
            let seq = self
                .inner
                .manager
                .queue_seq(&CoreItem::Batch(run.id().to_string()))
                .await
                .map_err(BatchError::Core)?
                .unwrap_or(i64::MAX);
            let id = ItemId(format!("batch:{}", run.id()));
            let prints = run.shares().iter().map(|s| s.prints).sum();
            found.push((
                seq,
                Item {
                    id,
                    seq,
                    title: run.title().to_owned(),
                    prints,
                    spool: run.spool_bytes(),
                    body: Body::Pack { run },
                    state: ItemState::Pending,
                    waiting_since: None,
                    failure_acked: false,
                    released: false,
                    secret: false,
                    blocked: false,
                    printer_problem: false,
                    armed: BTreeSet::new(),
                    failure: None,
                    label_sent: 0,
                },
            ));
        }
        for job in held {
            if picture_jobs.contains(&job.id) {
                continue;
            }
            if matches!(&job.origin, reyin_core::JobOrigin::Batch { batch, .. } if loaded.contains(batch))
            {
                continue;
            }
            let tagged = job
                .title
                .strip_prefix(PICTURE_JOB_TITLE)
                .is_some_and(|tag| ulid::Ulid::from_string(tag).is_ok());
            if tagged && matches!(job.origin, reyin_core::JobOrigin::Api) {
                // A picture job no record names: the process stopped between its submit and
                // its record. It was never released; it is canceled, never sent.
                if let Ok(h) = self.inner.manager.job(&job.id).await {
                    let _ = h.cancel().await;
                }
                continue;
            }
            if st
                .items
                .iter()
                .any(|i| matches!(&i.body, Body::Label { job: j, .. } if *j == job.id))
            {
                continue;
            }
            let seq = self
                .inner
                .manager
                .queue_seq(&CoreItem::Job(job.id))
                .await
                .map_err(BatchError::Core)?
                .unwrap_or(i64::MAX);
            let secret = matches!(job.pause_reason, Some(PauseReason::SecretsNotRetained));
            let part = part_of(&job);
            found.push((
                seq,
                Item {
                    id: ItemId(format!("job:{}", job.id.0)),
                    seq,
                    title: job.title.clone(),
                    prints: u64::from(job.labels_total.unwrap_or(1)),
                    spool: 0,
                    body: Body::Label {
                        job: job.id,
                        printer: job.printer.clone(),
                        copies: job.labels_total.unwrap_or(1),
                        records: 1,
                        size: None,
                        counter: false,
                        request: None,
                        released: false,
                        part,
                    },
                    state: if part.is_some_and(RunPart::stranded) || expired(&job) {
                        ItemState::NotResumable
                    } else {
                        ItemState::Pending
                    },
                    waiting_since: None,
                    failure_acked: false,
                    released: false,
                    secret,
                    blocked: false,
                    printer_problem: false,
                    armed: BTreeSet::new(),
                    failure: None,
                    label_sent: 0,
                },
            ));
        }
        found.sort_by_key(|(s, _)| *s);
        for (_, mut it) in found {
            if st.items.iter().any(|x| x.id == it.id) {
                continue;
            }
            it.seq = st.next_seq;
            st.next_seq += 1;
            let stored = match &it.body {
                Body::Picture(p) => {
                    Self::store_picture(self.inner.picture_store.get(), &it, p).await
                }
                _ => true,
            };
            if !stored {
                it.failure = Some("store".into());
                it.state = ItemState::Failed;
            }
            st.items.push(it);
        }
        // A reload is a change (Q15): a token taken before it is refused.
        self.touch(&mut st);
        drop(st);
        self.emit_changed().await;
        Ok(())
    }

    async fn emit_changed(&self) {
        let n = self.inner.state.lock().await.items.len();
        self.emit(QueueEvent::QueueChanged { items: n });
    }

    // ---- adding ---------------------------------------------------------------------

    fn check_limits(st: &State, prints: u64, spool: u64) -> Result<(), BatchError> {
        let live: Vec<&Item> = st.items.iter().filter(|i| !i.state.ended()).collect();
        if live.len() >= st.limits.items {
            return Err(BatchError::TooLarge {
                what: "queue-items",
                limit: st.limits.items as u64,
            });
        }
        if live
            .iter()
            .map(|i| i.prints)
            .sum::<u64>()
            .saturating_add(prints)
            > st.limits.prints
        {
            return Err(BatchError::TooLarge {
                what: "queue-prints",
                limit: st.limits.prints,
            });
        }
        if live
            .iter()
            .map(|i| i.spool)
            .sum::<u64>()
            .saturating_add(spool)
            > st.limits.spool
        {
            return Err(BatchError::TooLarge {
                what: "queue-spool",
                limit: st.limits.spool,
            });
        }
        Ok(())
    }

    /// Add a label: a core job submitted held. Its counters and copies are resolved
    /// and committed now.
    ///
    /// # Errors
    /// `TooLarge` (`queue-items`, `queue-prints`, `queue-spool`) and core errors.
    pub async fn add_label(&self, request: LabelRequest) -> Result<ItemId, BatchError> {
        let copies = request.options.copies.unwrap_or(1).max(1);
        let records = u32::try_from(request.data.len().max(1)).unwrap_or(u32::MAX);
        let prints = u64::from(copies) * u64::from(records);
        // Sizes are counted, never serialized: a secret label's values make no extra copy.
        let spool = (serde_json::to_vec(&request.label).map_or(0, |v| v.len())
            + request
                .data
                .iter()
                .map(crate::planner::record_bytes)
                .sum::<usize>()) as u64;
        let mut st = self.inner.state.lock().await;
        Self::check_limits(&st, prints, spool)?;
        let seq = st.next_seq;
        let secret = request.contains_secrets;
        let (job, size, counter) = self.submit_held(&request, copies, seq).await?;
        st.next_seq += 1;
        let id = ItemId(format!("job:{}", job.0));
        let title = request.title.clone();
        let printer = request.printer.clone();
        st.items.push(Item {
            id: id.clone(),
            seq,
            title,
            prints,
            spool,
            body: Body::Label {
                job,
                printer,
                copies,
                records,
                size: Some(size),
                counter,
                // A secret label keeps no request beyond the job.
                request: (!secret).then(|| Box::new(request)),
                released: false,
                part: None,
            },
            state: ItemState::Pending,
            // A secret label waits from the moment it is added, released or not.
            waiting_since: secret.then(Instant::now),
            failure_acked: false,
            released: false,
            secret,
            blocked: false,
            printer_problem: false,
            armed: BTreeSet::new(),
            failure: None,
            label_sent: 0,
        });
        self.touch(&mut st);
        drop(st);
        self.emit_changed().await;
        Ok(id)
    }

    async fn submit_held(
        &self,
        r: &LabelRequest,
        copies: u32,
        seq: i64,
    ) -> Result<(JobId, MediaSize, bool), BatchError> {
        let mut options = r.options.clone();
        options.copies = Some(copies);
        let printer = self.inner.manager.printer(&r.printer).await?;
        let job = printer
            .submit_with(SubmitRequest {
                document: Document::Label {
                    doc: Box::new(r.label.clone()),
                    data: r.data.clone(),
                },
                options,
                title: r.title.clone(),
                origin: JobOrigin::Api,
                hold: true,
                reprint_safe: false,
                contains_secrets: r.contains_secrets,
                render_time: None,
                // Untrusted unless a person typed the values (a sealed proof).
                untrusted_values: !r.trusted,
                value_source: r.source,
            })
            .await?;
        let id = job.id();
        if let Err(e) = self
            .inner
            .manager
            .set_queue_seq(&CoreItem::Job(id), seq)
            .await
        {
            // Never leave a held job the queue does not know.
            let _ = job.cancel().await;
            return Err(e.into());
        }
        Ok((id, r.label.media.size, crate::plan::has_counter(&r.label)))
    }

    // ---- pictures -------------------------------------------------------------------

    /// Add a rendered picture (the editor's "Add to queue"). Nothing is sent until a
    /// confirmed release (Q1); the raw adjustments are resolved only then, against the
    /// printer's ranges at that moment (Q10). A picture with `contains_secrets` lives in
    /// memory only: it is gone after a restart and expires after [`SECRET_EXPIRY`] waiting,
    /// like a secret label. Any other picture is stored and survives a restart.
    ///
    /// # Errors
    /// `TooLarge`: `queue-picture-copies` (copies outside 1 to 99), `queue-picture-bytes`
    /// (over 2 MiB), `queue-picture-items` (100 pictures waiting), `queue-picture-spool`
    /// (3 MiB of pictures waiting), and the queue limits; `InvalidSpec` (`png`) for bytes
    /// that are not a PNG, (`picture-store`) for a kept picture when no store is set.
    pub async fn add_picture_item(
        &self,
        job: PictureJob,
        contains_secrets: bool,
    ) -> Result<ItemId, BatchError> {
        let contains_secrets = contains_secrets || job.contains_secrets;
        let store = self.inner.picture_store.get();
        if store.is_none() && !contains_secrets {
            return Err(BatchError::InvalidSpec {
                field: "picture-store",
            });
        }
        if !PICTURE_COPIES.contains(&job.copies) {
            return Err(BatchError::TooLarge {
                what: "queue-picture-copies",
                limit: u64::from(*PICTURE_COPIES.end()),
            });
        }
        if job.png.len() > PICTURE_MAX_BYTES {
            return Err(BatchError::TooLarge {
                what: "queue-picture-bytes",
                limit: PICTURE_MAX_BYTES as u64,
            });
        }
        if !job.png.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err(BatchError::InvalidSpec { field: "png" });
        }
        let mut st = self.inner.state.lock().await;
        // Every picture not completed, canceled or expired counts, failed ones too: they
        // keep their bytes for a retry.
        let live: Vec<&Picture> = st
            .items
            .iter()
            .filter(|i| !matches!(i.state, ItemState::Completed | ItemState::Canceled))
            .filter_map(|i| match &i.body {
                Body::Picture(p) if !p.expired => Some(&**p),
                _ => None,
            })
            .collect();
        if live.len() >= PICTURE_MAX_ITEMS {
            return Err(BatchError::TooLarge {
                what: "queue-picture-items",
                limit: PICTURE_MAX_ITEMS as u64,
            });
        }
        if live.iter().map(|p| p.png.len()).sum::<usize>() + job.png.len() > PICTURE_MAX_TOTAL_BYTES
        {
            return Err(BatchError::TooLarge {
                what: "queue-picture-spool",
                limit: PICTURE_MAX_TOTAL_BYTES as u64,
            });
        }
        Self::check_limits(&st, u64::from(job.copies), job.png.len() as u64)?;
        let seq = st.next_seq;
        let stem = ulid::Ulid::new().to_string().to_lowercase();
        let picture = Picture {
            png: job.png,
            media: job.media_size,
            dpi: job.dpi,
            copies: job.copies,
            printer: job.printer,
            adjust: job.adjust,
            sent_before: 0,
            sent_now: 0,
            job: None,
            done: false,
            expired: false,
            stored: (!contains_secrets).then(|| stem.clone()),
        };
        let it = Item {
            id: ItemId(format!("pic:{stem}")),
            seq,
            title: job.title,
            prints: u64::from(job.copies),
            spool: picture.png.len() as u64,
            body: Body::Picture(Box::new(picture)),
            state: ItemState::Pending,
            // A secret picture waits from the moment it is added.
            waiting_since: contains_secrets.then(Instant::now),
            failure_acked: false,
            released: false,
            secret: contains_secrets,
            blocked: false,
            printer_problem: false,
            armed: BTreeSet::new(),
            failure: None,
            label_sent: 0,
        };
        if let Body::Picture(p) = &it.body
            && !contains_secrets
            && !Self::store_picture(store, &it, p).await
        {
            return Err(BatchError::Store("picture store".into()));
        }
        st.next_seq += 1;
        let id = it.id.clone();
        st.items.push(it);
        self.touch(&mut st);
        drop(st);
        self.emit_changed().await;
        Ok(id)
    }

    /// Submit one held copy, with adjustments resolved against the printer's current ranges.
    /// A one-copy submission lets the queue stop at the boundary in Q6.
    async fn submit_picture(
        manager: &Manager,
        p: &mut Picture,
        tag: &str,
        secret: bool,
    ) -> Result<(), BatchError> {
        let remaining = u64::from(p.copies).saturating_sub(p.sent());
        if remaining == 0 {
            p.done = true;
            return Ok(());
        }
        let printer = manager.printer(&p.printer).await?;
        let caps = printer.capabilities().await?;
        let mut options = PrintOptions {
            copies: Some(1),
            media_size: Some(p.media),
            ..Default::default()
        };
        p.adjust
            .resolve(caps.tear_offset, caps.media_offset)
            .apply_to(&mut options);
        let job = printer
            .submit_with(SubmitRequest {
                document: Document::Bytes {
                    format: DocumentFormat::Png,
                    data: p.png.clone(),
                },
                options,
                // Tagged so a restart finds a held picture job no record names (a crash
                // between this submit and the record) and cancels it.
                title: format!("{PICTURE_JOB_TITLE}{tag}"),
                origin: JobOrigin::Api,
                hold: true,
                reprint_safe: false,
                contains_secrets: secret,
                render_time: None,
                // A rendered picture carries no field values.
                untrusted_values: false,
                value_source: ValueSource::unattended(),
            })
            .await?;
        p.job = Some(job.id());
        p.sent_now = 0;
        Ok(())
    }

    /// The store could not record a picture: end its submission (canceled, sent copies
    /// kept) and fail it with the reason `store`.
    async fn store_failed(
        manager: &Manager,
        p: &mut Picture,
        failure: &mut Option<String>,
    ) -> ItemState {
        if let Some(job) = p.job.take()
            && let Ok(h) = manager.job(&job).await
        {
            let _ = h.cancel().await;
            if let Ok(info) = h.info().await {
                p.sent_now = u64::from(info.labels_sent);
            }
        }
        p.sent_before = (p.sent_before + p.sent_now).min(u64::from(p.copies));
        p.sent_now = 0;
        *failure = Some("store".into());
        ItemState::Failed
    }

    /// Store a picture (PNG, then its record). Returns whether it worked.
    async fn store_picture(dir: Option<&PathBuf>, it: &Item, p: &Picture) -> bool {
        let (Some(dir), Some(stem)) = (dir, &p.stored) else {
            return true;
        };
        let (d, path, png) = (dir.clone(), dir.join(format!("{stem}.png")), p.png.clone());
        let wrote = fs(move || path.exists() || write_atomic(&d, &path, &png).is_ok()).await;
        if wrote != Some(true) {
            return false;
        }
        Self::write_record(
            Some(dir),
            stem,
            &it.title,
            it.seq,
            it.failure.as_deref(),
            p,
            p.job,
        )
        .await
    }

    /// Write the record of a stored picture (atomically and durably). Returns whether it
    /// worked.
    async fn write_record(
        dir: Option<&Path>,
        stem: &str,
        title: &str,
        seq: i64,
        failure: Option<&str>,
        p: &Picture,
        job: Option<JobId>,
    ) -> bool {
        let Some(dir) = dir else { return true };
        let rec = PictureRecord {
            title: title.to_owned(),
            media: p.media,
            dpi: p.dpi,
            copies: p.copies,
            printer: p.printer.clone(),
            adjust: p.adjust,
            sent: p.sent(),
            submission_baseline: job.or(p.job).map(|_| p.sent_before),
            seq,
            job: job.or(p.job),
            failure: failure.map(str::to_owned),
        };
        let Ok(bytes) = serde_json::to_vec(&rec) else {
            return false;
        };
        let (d, path) = (dir.to_owned(), dir.join(format!("{stem}.json")));
        fs(move || write_atomic(&d, &path, &bytes).is_ok())
            .await
            .unwrap_or(false)
    }

    async fn unstore(dir: &Path, stem: &str) {
        let (json, png) = (
            dir.join(format!("{stem}.json")),
            dir.join(format!("{stem}.png")),
        );
        let _ = fs(move || {
            let _ = std::fs::remove_file(json);
            let _ = std::fs::remove_file(png);
        })
        .await;
    }

    /// Load the stored pictures after a restart. A submission that was in flight is ended
    /// (its sent copies are kept); nothing is released (Q2). Returns `(seq, job, item)`.
    async fn load_pictures(&self) -> Result<Vec<(i64, Option<JobId>, Item)>, BatchError> {
        let Some(dir) = self.inner.picture_store.get() else {
            return Ok(Vec::new());
        };
        let d = dir.clone();
        // Only files named by a ULID stem are queue pictures; anything else is left alone.
        let found = fs(move || -> std::io::Result<Vec<StoredFiles>> {
            let mut paths: Vec<PathBuf> = std::fs::read_dir(&d)?
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.extension().is_some_and(|x| x == "json"))
                .collect();
            paths.sort();
            let mut out = Vec::new();
            for path in paths {
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                if ulid::Ulid::from_string(stem).is_err() {
                    continue;
                }
                // A damaged record or a missing PNG is skipped (and left for a person).
                let (Ok(rec), Ok(png)) = (
                    std::fs::read(&path),
                    std::fs::read(d.join(format!("{stem}.png"))),
                ) else {
                    continue;
                };
                out.push((stem.to_owned(), rec, png));
            }
            Ok(out)
        })
        .await
        .ok_or_else(|| BatchError::Store("picture store".into()))?
        .map_err(|e| BatchError::Store(e.kind().to_string()))?;
        let mut out = Vec::new();
        for (stem, text, png) in found {
            let Ok(mut rec) = serde_json::from_slice::<PictureRecord>(&text) else {
                continue;
            };
            let job = rec.job.take();
            if let Some(job) = job
                && let Ok(h) = self.inner.manager.job(&job).await
                && let Ok(info) = h.info().await
            {
                if !info.state.is_terminal() {
                    // In flight at the crash: it waits again (Q2).
                    let _ = h.cancel().await;
                }
                let info = h.info().await.unwrap_or(info);
                // Old records stored cumulative progress. The original submission requested
                // every remaining copy, so its total recovers the pre-submission count.
                let baseline = rec.submission_baseline.or_else(|| {
                    info.labels_total
                        .map(|total| u64::from(rec.copies.saturating_sub(total)))
                });
                if let Some(baseline) = baseline {
                    rec.sent = rec
                        .sent
                        .max(baseline.saturating_add(u64::from(info.labels_sent)))
                        .min(u64::from(rec.copies));
                } else {
                    rec.sent = rec
                        .sent
                        .max(u64::from(info.labels_sent))
                        .min(u64::from(rec.copies));
                }
                match info.state {
                    JobState::Completed if rec.submission_baseline.is_none() => {
                        rec.sent = u64::from(rec.copies);
                    }
                    JobState::Completed => {
                        rec.sent = rec.sent.max(rec.submission_baseline.unwrap_or(0) + 1);
                    }
                    JobState::Failed => {
                        rec.failure.get_or_insert_with(|| {
                            info.error
                                .map_or_else(|| "print failed".to_owned(), |c| format!("{c:?}"))
                        });
                    }
                    _ => {}
                }
            }
            if rec.sent >= u64::from(rec.copies) {
                Self::unstore(dir, &stem).await;
                continue;
            }
            let picture = Picture {
                png: Bytes::from(png),
                media: rec.media,
                dpi: rec.dpi,
                copies: rec.copies,
                printer: rec.printer,
                adjust: rec.adjust,
                sent_before: rec.sent,
                sent_now: 0,
                job: None,
                done: false,
                expired: false,
                stored: Some(stem.clone()),
            };
            let state = if rec.failure.is_some() {
                ItemState::Failed
            } else {
                ItemState::Pending
            };
            out.push((
                rec.seq,
                job,
                Item {
                    id: ItemId(format!("pic:{stem}")),
                    seq: rec.seq,
                    title: rec.title,
                    prints: u64::from(rec.copies),
                    spool: picture.png.len() as u64,
                    body: Body::Picture(Box::new(picture)),
                    state,
                    waiting_since: None,
                    // A failure from before the restart does not pause a group again: the
                    // item shows it and waits for a retry.
                    failure_acked: true,
                    released: state == ItemState::Failed,
                    secret: false,
                    blocked: false,
                    printer_problem: false,
                    armed: BTreeSet::new(),
                    failure: rec.failure,
                    label_sent: 0,
                },
            ));
        }
        Ok(out)
    }

    /// Add a pack run. A plan without secrets is started `Pending` (nothing is
    /// submitted) and journaled with its position; it survives a restart. A plan with a
    /// secret (a prompt, or a Secret column) is kept **in this process only**: it is `Pending`
    /// once every value is supplied and `AwaitingSecret` until then.
    ///
    /// # Errors
    /// `TooLarge` (`queue-*`), `PackSecretLinkRefused` (a plaintext network link without the host
    /// flag, or unbonded Bluetooth), `PackSecretTransport` (the per-run confirmation is missing),
    /// and the errors of `start_pack`.
    pub async fn add(&self, plan: PackPlan, opts: StartOptions) -> Result<ItemId, BatchError> {
        let mut plan = plan;
        // A typed plan needs a person's host, which the queue's runs never carry: refused now,
        // before a secret is held.
        self.inner.runs.check_origin(&plan)?;
        // Whatever the run service holds, a typed plan never queues (P-4).
        if plan.preview().origin == OriginKind::EditorTyped {
            return Err(BatchError::InvalidSpec { field: "origin" });
        }
        let prints = plan.preview().prints;
        // A plan that could never start is refused now, not when its turn comes.
        if plan.preview().ready == 0 {
            return Err(BatchError::InvalidSpec { field: "ready" });
        }
        if plan.preview().invalid > 0 && !opts.accept_invalid {
            return Err(BatchError::InvalidSpec {
                field: "accept_invalid",
            });
        }
        let mut st = self.inner.state.lock().await;
        Self::check_limits(&st, prints, 0)?;
        let seq = st.next_seq;
        let mut o = opts;
        o.start_mode = StartMode::Pending;
        let title = plan.title().to_owned();
        if plan.contains_secrets() {
            plan.ensure_blocking_free()?;
            self.inner.runs.check_plan_transport(&plan, opts).await?;
            let (shares, counter) = plan_shares(&plan);
            st.next_seq += 1;
            let id = ItemId(format!("mem:{}", st.next_id));
            st.next_id += 1;
            st.items.push(Item {
                id: id.clone(),
                seq,
                title,
                prints,
                spool: 0,
                body: Body::SecretPack {
                    plan: Box::new(PlanSlot(plan)),
                    opts: o,
                    supplied_at: None,
                    run: None,
                    shares,
                    counter,
                },
                state: ItemState::AwaitingSecret,
                waiting_since: None,
                failure_acked: false,
                released: false,
                secret: true,
                blocked: false,
                printer_problem: false,
                armed: BTreeSet::new(),
                failure: None,
                label_sent: 0,
            });
            self.touch(&mut st);
            drop(st);
            self.emit_changed().await;
            return Ok(id);
        }
        let run = self.inner.runs.start_from(&mut plan, o, Some(seq)).await?;
        st.next_seq += 1;
        let id = ItemId(format!("batch:{}", run.id()));
        if st.items.iter().any(|i| i.id == id) {
            // The same idempotency key returned the run that is already queued.
            return Ok(id);
        }
        let spool = run.spool_bytes();
        st.items.push(Item {
            id: id.clone(),
            seq,
            title,
            prints,
            spool,
            body: Body::Pack { run },
            state: ItemState::Pending,
            waiting_since: None,
            failure_acked: false,
            released: false,
            secret: false,
            blocked: false,
            printer_problem: false,
            armed: BTreeSet::new(),
            failure: None,
            label_sent: 0,
        });
        self.touch(&mut st);
        drop(st);
        self.emit_changed().await;
        Ok(id)
    }

    /// Supply the value of a prompt of a queued secret pack. A person must be present: this
    /// is the only way a value enters the queue. The value waits at most 15 minutes
    /// for its turn.
    ///
    /// # Errors
    /// `InvalidSpec` for an unknown item or prompt, and the errors of
    /// [`PackPlan::supply_secret`].
    pub async fn supply_secret(
        &self,
        item: &ItemId,
        member: &str,
        key: &str,
        value: SecretText,
    ) -> Result<(), BatchError> {
        let mut st = self.inner.state.lock().await;
        let Some(it) = st.items.iter_mut().find(|i| &i.id == item) else {
            return Err(BatchError::InvalidSpec { field: "item" });
        };
        let Body::SecretPack {
            plan,
            supplied_at,
            run,
            ..
        } = &mut it.body
        else {
            return Err(BatchError::InvalidSpec { field: "item" });
        };
        if run.is_some() {
            return Err(BatchError::InvalidSpec { field: "item" });
        }
        let host = CorePlanHost::new(&self.inner.manager);
        plan.0
            .supply_secret(
                &host,
                &Engine::new(),
                member,
                key,
                value,
                &reyin_data::Budget::default(),
            )
            .await?;
        // The clock starts with the first value and is not extended by the next one.
        supplied_at.get_or_insert_with(Instant::now);
        if matches!(plan.0.state(), crate::pack::PlanState::Ready) {
            it.state = ItemState::Pending;
        }
        let id = it.id.clone();
        // The group that paused for this item goes on.
        for g in st.groups.values_mut() {
            if matches!(&g.pause, Some(GroupPause::NeedsSecret { item }) if *item == id) {
                g.pause = None;
            }
        }
        self.touch(&mut st);
        drop(st);
        self.emit_changed().await;
        Ok(())
    }

    // ---- reading --------------------------------------------------------------------

    /// The items in queue order.
    ///
    /// # Errors
    /// Core errors while reading job states.
    pub async fn list(&self) -> Result<Vec<QueueItem>, BatchError> {
        let mut st = self.inner.state.lock().await;
        self.refresh(&mut st).await?;
        Ok(Self::snapshot(&st))
    }

    /// The items grouped by printer. An item for two printers is in both groups.
    ///
    /// # Errors
    /// Core errors while reading job states.
    pub async fn groups(&self) -> Result<Vec<QueueGroup>, BatchError> {
        let mut st = self.inner.state.lock().await;
        self.refresh(&mut st).await?;
        let snap = Self::snapshot(&st);
        Ok(self.groups_of(&st, &snap).await)
    }

    async fn groups_of(&self, st: &State, snap: &[QueueItem]) -> Vec<QueueGroup> {
        let mut by: BTreeMap<PrinterId, Vec<(ItemId, QueueShare)>> = BTreeMap::new();
        for it in snap {
            for s in &it.shares {
                by.entry(s.printer.clone())
                    .or_default()
                    .push((it.id.clone(), s.clone()));
            }
        }
        // Run-level media holds show on the group too.
        let mut holds: BTreeMap<PrinterId, GroupPause> = BTreeMap::new();
        for it in &st.items {
            let run = match &it.body {
                Body::Pack { run } => Some(run),
                Body::SecretPack { run: Some(r), .. } => Some(r),
                _ => None,
            };
            if let Some(run) = run {
                for (p, size) in run.held_printers().await {
                    holds.insert(
                        p,
                        GroupPause::MediaChange {
                            item: it.id.clone(),
                            size,
                        },
                    );
                }
            }
        }
        by.into_iter()
            .map(|(printer, items)| {
                let pause = st
                    .groups
                    .get(&printer)
                    .and_then(|g| g.pause.clone())
                    .or_else(|| holds.get(&printer).cloned());
                QueueGroup {
                    state: pause.map_or(GroupState::Running, GroupState::Paused),
                    printer,
                    items,
                }
            })
            .collect()
    }

    fn snapshot(st: &State) -> Vec<QueueItem> {
        let mut items: Vec<&Item> = st.items.iter().collect();
        items.sort_by_key(|i| (i.seq, i.id.0.clone()));
        items.into_iter().map(Self::view).collect()
    }

    fn view(it: &Item) -> QueueItem {
        // Runs count their prints as sent when they complete (their rows are not read here).
        let run_sent = |prints: u64| {
            if it.state == ItemState::Completed {
                prints
            } else {
                0
            }
        };
        let (kind, shares, counter, copies) = match &it.body {
            Body::Label {
                printer,
                copies,
                records,
                counter,
                ..
            } => (
                QueueKind::Label,
                vec![QueueShare {
                    printer: printer.clone(),
                    prints: u64::from(*copies) * u64::from(*records),
                    sent: it.label_sent,
                    state: it.state,
                }],
                *counter,
                *copies,
            ),
            Body::Picture(p) => (
                QueueKind::Picture,
                vec![QueueShare {
                    printer: p.printer.clone(),
                    prints: u64::from(p.copies),
                    sent: p.sent(),
                    state: it.state,
                }],
                false,
                p.copies,
            ),
            Body::Pack { run } => (
                QueueKind::Pack,
                run.shares()
                    .iter()
                    .map(|s| QueueShare {
                        printer: s.printer.clone(),
                        prints: s.prints,
                        sent: run_sent(s.prints),
                        state: it.state,
                    })
                    .collect(),
                run.has_counter(),
                1,
            ),
            Body::SecretPack {
                shares,
                counter,
                run,
                ..
            } => (
                QueueKind::Pack,
                shares
                    .iter()
                    .map(|s| QueueShare {
                        printer: s.printer.clone(),
                        prints: s.prints,
                        sent: run_sent(s.prints),
                        state: it.state,
                    })
                    .collect(),
                *counter || run.as_ref().is_some_and(PackRun::has_counter),
                1,
            ),
        };
        let counter_note = counter.then_some(match kind {
            QueueKind::Label => CounterNote::AssignedWhenAdded,
            _ => CounterNote::AssignedWhenPrinting,
        });
        let sent = shares.iter().map(|s| s.sent).sum();
        QueueItem {
            id: it.id.clone(),
            kind,
            title: it.title.clone(),
            prints: it.prints,
            copies,
            sent,
            failure: it.failure.clone(),
            shares,
            state: it.state,
            counter_note,
            secret: it.secret,
            part: it.part(),
        }
    }

    /// Re-read the state of every item. A change a person sees (a failure, a pause, an
    /// item that can no longer resume) raises the revision; the progress of released shares
    /// (`sent`, `Pending` to `Running` to `Completed`) does not (Q1).
    async fn refresh(&self, st: &mut State) -> Result<(), BatchError> {
        let store = self.inner.picture_store.get().cloned();
        let mut visible = false;
        let mut copies_sent: Vec<QueueEvent> = Vec::new();
        for it in &mut st.items {
            let before = (it.state, it.failure.is_some());
            let part_before = it.part();
            if it.blocked {
                // Fail closed: a blocked item is Failed with a reason, and any later refresh
                // that finds it not yet set makes the change visible (Q15).
                if it.state != ItemState::Failed {
                    it.state = ItemState::Failed;
                }
                if it.failure.is_none() {
                    it.failure = Some("run failed".to_owned());
                }
                if it.state != before.0 || it.failure.is_some() != before.1 {
                    visible = true;
                }
                continue;
            }
            it.printer_problem = false;
            let new = match &mut it.body {
                Body::Label {
                    job,
                    released,
                    printer,
                    part,
                    ..
                } => {
                    let (job, released, printer) = (*job, *released, printer.clone());
                    let info = self.inner.manager.job(&job).await?.info().await?;
                    let stranded = part.is_some_and(RunPart::stranded);
                    if let Some(part) = part {
                        part.holds_printer = stranded && info.state == JobState::Paused;
                    }
                    // Not for a stranded part: Continue would not move it, only Remove does.
                    it.printer_problem = !stranded
                        && info.state == JobState::Paused
                        && matches!(
                            info.pause_reason,
                            Some(PauseReason::Printer { .. } | PauseReason::Offline)
                        );
                    let sent = u64::from(info.labels_sent);
                    if sent != it.label_sent {
                        it.label_sent = sent;
                        copies_sent.push(QueueEvent::CopySent {
                            item: it.id.clone(),
                            printer,
                            sent,
                        });
                    }
                    let state = match info.state {
                        JobState::Held
                            if matches!(
                                info.pause_reason,
                                Some(PauseReason::SecretsNotRetained)
                            ) =>
                        {
                            ItemState::NotResumable
                        }
                        JobState::Held | JobState::Paused if stranded => ItemState::NotResumable,
                        // Found at a restart, and never released from here (see `expired`).
                        JobState::Held
                            if !released
                                && matches!(info.pause_reason, Some(PauseReason::Expired)) =>
                        {
                            ItemState::NotResumable
                        }
                        JobState::Held if !released => ItemState::Pending,
                        JobState::Held | JobState::Paused => ItemState::Paused,
                        JobState::Pending | JobState::Processing | JobState::Reconnecting => {
                            ItemState::Running
                        }
                        JobState::Completed => ItemState::Completed,
                        JobState::Canceled => ItemState::Canceled,
                        _ => ItemState::Failed,
                    };
                    if state == ItemState::Failed && it.failure.is_none() {
                        it.failure = Some(
                            info.error
                                .map_or_else(|| "print failed".to_owned(), |c| format!("{c:?}")),
                        );
                    }
                    state
                }
                Body::Picture(p) => {
                    let sent_was = p.sent();
                    let had_job = p.job.is_some();
                    let mut state = self.picture_state(p, &mut it.failure).await?;
                    if p.job.is_none() && state == ItemState::Pending {
                        if had_job {
                            it.released = false;
                        }
                        // Activity stays visible between copies so the separate single-print
                        // path cannot start while the queue has more authorized copies to send.
                        if p.sent() > 0
                            && !it.armed.is_empty()
                            && st
                                .groups
                                .get(&p.printer)
                                .is_none_or(|group| group.pause.is_none())
                        {
                            state = ItemState::Running;
                        }
                    }
                    if p.sent() != sent_was {
                        copies_sent.push(QueueEvent::CopySent {
                            item: it.id.clone(),
                            printer: p.printer.clone(),
                            sent: p.sent(),
                        });
                    }
                    if p.done {
                        p.png = Bytes::new();
                        it.waiting_since = None;
                        // Every copy was sent: the stored record is no longer needed.
                        if let (Some(dir), Some(stem)) = (store.as_deref(), p.stored.take()) {
                            Self::unstore(dir, &stem).await;
                        }
                    } else if (p.sent() != sent_was || before.0 != state)
                        && let Some(stem) = p.stored.clone()
                        && !Self::write_record(
                            store.as_deref(),
                            &stem,
                            &it.title,
                            it.seq,
                            it.failure.as_deref(),
                            p,
                            None,
                        )
                        .await
                    {
                        // The record no longer says what was sent: stop sending.
                        state = Self::store_failed(&self.inner.manager, p, &mut it.failure).await;
                    }
                    state
                }
                Body::Pack { run } => {
                    it.printer_problem = run.printer_problem().await;
                    Self::run_state(run).await
                }
                Body::SecretPack { run: Some(run), .. } => {
                    it.printer_problem = run.printer_problem().await;
                    Self::run_state(run).await
                }
                Body::SecretPack {
                    plan, run: None, ..
                } => {
                    if matches!(plan.0.state(), crate::pack::PlanState::Ready) {
                        ItemState::Pending
                    } else {
                        ItemState::AwaitingSecret
                    }
                }
            };
            if new == ItemState::Failed {
                if it.failure.is_none() && !matches!(it.body, Body::Label { .. }) {
                    it.failure = Some("run failed".to_owned());
                }
            } else if matches!(it.body, Body::Pack { .. } | Body::SecretPack { .. }) {
                // A run that is no longer Failed (its own Retry failed, a Continue, a pause)
                // no longer carries the old reason; the drawer must not offer a stale retry.
                it.failure = None;
            }
            // An item canceled by expiry stays awaiting its secret.
            if it.state != ItemState::AwaitingSecret
                || !matches!(it.body, Body::Label { .. })
                || new != ItemState::Canceled
            {
                it.state = new;
            }
            let progress = matches!(it.state, ItemState::Running | ItemState::Completed);
            if (it.state != before.0 && !progress)
                || it.failure.is_some() != before.1
                || it.part() != part_before
            {
                visible = true;
            }
        }
        for e in copies_sent {
            self.emit(e);
        }
        if visible {
            self.touch(st);
        }
        Ok(())
    }

    /// The state of a picture from its current submission. A printer problem (media out,
    /// cover open, offline) ends the submission: the picture fails with a reason, keeps the
    /// copies it sent, and its printer group waits for a person (Q4, Q16).
    async fn picture_state(
        &self,
        p: &mut Picture,
        failure: &mut Option<String>,
    ) -> Result<ItemState, BatchError> {
        if p.expired {
            return Ok(ItemState::AwaitingSecret);
        }
        let Some(job) = p.job else {
            return Ok(if p.done {
                ItemState::Completed
            } else if failure.is_some() {
                ItemState::Failed
            } else {
                ItemState::Pending
            });
        };
        let handle = self.inner.manager.job(&job).await?;
        let info = handle.info().await?;
        p.sent_now = u64::from(info.labels_sent);
        let end = |p: &mut Picture| {
            p.sent_before = (p.sent_before + p.sent_now).min(u64::from(p.copies));
            p.sent_now = 0;
            p.job = None;
        };
        Ok(match info.state {
            JobState::Pending | JobState::Processing | JobState::Reconnecting | JobState::Held => {
                ItemState::Running
            }
            JobState::Paused => {
                let reason = match info.pause_reason {
                    Some(PauseReason::Printer { .. }) => "printer problem",
                    Some(PauseReason::Offline) => "printer offline",
                    _ => "paused",
                };
                let _ = handle.cancel().await;
                let info = handle.info().await?;
                p.sent_now = u64::from(info.labels_sent);
                // `sent` counts copies sent to the printer, not confirmed printed: copies
                // in its buffer when it stopped may never print, and a retry does not
                // send them again.
                let unsure = p.sent_now;
                end(p);
                *failure = Some(format!(
                    "{reason}; up to {unsure} sent copies may not have printed"
                ));
                ItemState::Failed
            }
            JobState::Completed => {
                p.sent_now = p.sent_now.max(1);
                end(p);
                p.done = p.sent_before >= u64::from(p.copies);
                if p.done {
                    ItemState::Completed
                } else {
                    ItemState::Pending
                }
            }
            JobState::Canceled => {
                end(p);
                if failure.is_some() {
                    ItemState::Failed
                } else {
                    ItemState::Pending
                }
            }
            _ => {
                end(p);
                *failure = Some(
                    info.error
                        .map_or_else(|| "print failed".to_owned(), |c| format!("{c:?}")),
                );
                ItemState::Failed
            }
        })
    }

    async fn run_state(run: &PackRun) -> ItemState {
        match run.state().await {
            BatchState::Pending => ItemState::Pending,
            BatchState::Running | BatchState::Canceling => ItemState::Running,
            BatchState::Paused => ItemState::Paused,
            BatchState::Completed => ItemState::Completed,
            BatchState::Canceled => ItemState::Canceled,
            _ => ItemState::Failed,
        }
    }

    // ---- editing --------------------------------------------------------------------

    /// Move an item before another (or to the end with `None`). Only items that have not
    /// started can move.
    ///
    /// # Errors
    /// `InvalidSpec` for an unknown item, `InvalidState`-like refusal for one that started.
    pub async fn move_item(
        &self,
        item: &ItemId,
        before: Option<&ItemId>,
    ) -> Result<(), BatchError> {
        let mut st = self.inner.state.lock().await;
        self.refresh(&mut st).await?;
        let mut order: Vec<usize> = (0..st.items.len()).collect();
        order.sort_by_key(|&i| (st.items[i].seq, st.items[i].id.0.clone()));
        let Some(pos) = order.iter().position(|&i| &st.items[i].id == item) else {
            return Err(BatchError::InvalidSpec { field: "item" });
        };
        let source = &st.items[order[pos]];
        if source.state.started() || matches!(&source.body, Body::Picture(p) if p.sent() > 0) {
            return Err(BatchError::InvalidSpec {
                field: "item-started",
            });
        }
        let moving = order.remove(pos);
        let at = match before {
            None => order.len(),
            Some(b) => order
                .iter()
                .position(|&i| &st.items[i].id == b)
                .ok_or(BatchError::InvalidSpec { field: "before" })?,
        };
        order.insert(at, moving);
        // New positions 1..=n, written for the items whose position changed.
        let mut changed: Vec<usize> = Vec::new();
        for (n, &i) in order.iter().enumerate() {
            let seq = n as i64 + 1;
            if st.items[i].seq != seq {
                st.items[i].seq = seq;
                changed.push(i);
            }
        }
        st.next_seq = st.next_seq.max(order.len() as i64 + 1);
        for i in changed {
            let seq = st.items[i].seq;
            match &st.items[i].body {
                Body::Label { job, .. } => {
                    self.inner
                        .manager
                        .set_queue_seq(&CoreItem::Job(*job), seq)
                        .await?;
                }
                Body::Pack { run } => {
                    self.inner
                        .manager
                        .set_queue_seq(&CoreItem::Batch(run.id().to_string()), seq)
                        .await?;
                }
                Body::Picture(p) => {
                    if let Some(stem) = &p.stored {
                        let it = &st.items[i];
                        if !Self::write_record(
                            self.inner.picture_store.get().map(PathBuf::as_path),
                            stem,
                            &it.title,
                            seq,
                            it.failure.as_deref(),
                            p,
                            None,
                        )
                        .await
                        {
                            return Err(BatchError::Store("picture store".into()));
                        }
                    }
                }
                // In memory only.
                Body::SecretPack { .. } => {}
            }
        }
        self.touch(&mut st);
        drop(st);
        self.emit_changed().await;
        Ok(())
    }

    /// Remove an item: a held job or a pending pack is canceled and its spool
    /// removed; an item that ended, awaits a secret or cannot resume is dropped. An item that is
    /// running or paused is refused: cancel it through its run.
    ///
    /// # Errors
    /// `InvalidSpec` for an unknown item or one that is running.
    pub async fn remove(&self, item: &ItemId) -> Result<(), BatchError> {
        let mut st = self.inner.state.lock().await;
        self.refresh(&mut st).await?;
        let Some(pos) = st.items.iter().position(|i| &i.id == item) else {
            return Err(BatchError::InvalidSpec { field: "item" });
        };
        self.remove_locked(&mut st, pos).await?;
        self.touch(&mut st);
        drop(st);
        self.emit_changed().await;
        Ok(())
    }

    async fn remove_locked(&self, st: &mut State, pos: usize) -> Result<(), BatchError> {
        if matches!(st.items[pos].state, ItemState::Running | ItemState::Paused) {
            return Err(BatchError::InvalidSpec {
                field: "item-started",
            });
        }
        // Cancel first; the item leaves the list only when that worked.
        {
            let it = &st.items[pos];
            match &it.body {
                Body::Label { job, .. } => {
                    if !it.state.ended() {
                        let h = self.inner.manager.job(job).await?;
                        // A held job whose secret was not kept can still be canceled.
                        h.cancel().await?;
                    }
                }
                Body::Pack { run } | Body::SecretPack { run: Some(run), .. } => {
                    self.end_run(run).await?;
                }
                Body::Picture(p) => {
                    if let Some(job) = p.job {
                        let h = self.inner.manager.job(&job).await?;
                        if !h.info().await?.state.is_terminal() {
                            h.cancel().await?;
                        }
                    }
                    if let (Some(dir), Some(stem)) = (self.inner.picture_store.get(), &p.stored) {
                        Self::unstore(dir, stem).await;
                    }
                }
                Body::SecretPack { .. } => {}
            }
        }
        st.items.remove(pos);
        Ok(())
    }

    async fn end_run(&self, run: &PackRun) -> Result<(), BatchError> {
        if !run.state().await.is_finished() {
            run.cancel().await?;
            for _ in 0..50 {
                run.drive().await?;
                if run.state().await.is_finished() {
                    break;
                }
            }
        }
        if run.state().await.is_finished() {
            self.inner.runs.delete(run.id()).await?;
            Ok(())
        } else {
            // Still ending: the item stays in the list.
            Err(BatchError::InvalidSpec {
                field: "item-ending",
            })
        }
    }

    /// Withdraw unused releases and remove every item that is not in flight. A waiting
    /// [`RunPart`] that is not [`PartFate::Lost`] stays: its run or batch can still print it, and
    /// canceling it here would cut that short without saying so. [`remove`](Self::remove), which
    /// names the item, gives it up.
    ///
    /// # Errors
    /// As [`remove`](Self::remove).
    pub async fn clear(&self) -> Result<(), BatchError> {
        let mut st = self.inner.state.lock().await;
        for item in &mut st.items {
            item.armed.clear();
        }
        self.touch(&mut st);
        self.refresh(&mut st).await?;
        let mut result = Ok(());
        for pos in (0..st.items.len()).rev() {
            let item = &st.items[pos];
            if !matches!(item.state, ItemState::Running | ItemState::Paused)
                && !item.kept_by_clear()
                && let Err(error) = self.remove_locked(&mut st, pos).await
            {
                result = Err(error);
                break;
            }
        }
        drop(st);
        self.emit_changed().await;
        result
    }

    /// Change the copies of a held label: the held job is canceled and a new held
    /// job with the new copies takes its position. A crash between the two loses the item and
    /// never duplicates it. Counter values the canceled job consumed are not returned.
    ///
    /// # Errors
    /// `InvalidSpec` (`copies`) for a number outside `1..=1000`, for an item that is not a held
    /// label added by this process, or for a batch or pack item.
    pub async fn set_copies(&self, item: &ItemId, copies: u32) -> Result<CopiesChange, BatchError> {
        if !(1..=1000).contains(&copies) {
            return Err(BatchError::InvalidSpec { field: "copies" });
        }
        let mut st = self.inner.state.lock().await;
        self.refresh(&mut st).await?;
        let limits = st.limits;
        let Some(pos) = st.items.iter().position(|i| &i.id == item) else {
            return Err(BatchError::InvalidSpec { field: "item" });
        };
        let (old_job, req, records, seq, old_prints, spool_now) = {
            let it = &mut st.items[pos];
            let Body::Label {
                job,
                request,
                records,
                ..
            } = &mut it.body
            else {
                return Err(BatchError::InvalidSpec { field: "copies" });
            };
            if it.state != ItemState::Pending {
                return Err(BatchError::InvalidSpec { field: "copies" });
            }
            let Some(req) = request.take() else {
                return Err(BatchError::InvalidSpec { field: "copies" });
            };
            (*job, req, *records, it.seq, it.prints, it.spool)
        };
        let new_prints = u64::from(copies) * u64::from(records);
        // The limits of the new size, without the item's old one.
        let others: u64 = st
            .items
            .iter()
            .filter(|i| !i.state.ended() && &i.id != item)
            .map(|i| i.prints)
            .sum();
        let restore = |st: &mut State, req: Box<LabelRequest>| {
            if let Body::Label { request, .. } = &mut st.items[pos].body {
                *request = Some(req);
            }
        };
        if others.saturating_add(new_prints) > limits.prints {
            restore(&mut st, req);
            return Err(BatchError::TooLarge {
                what: "queue-prints",
                limit: limits.prints,
            });
        }
        let _ = (old_prints, spool_now);
        // Cancel first, then submit: a crash in between loses the item, never duplicates it.
        let handle = self.inner.manager.job(&old_job).await?;
        if let Err(e) = handle.cancel().await {
            restore(&mut st, req);
            return Err(e.into());
        }
        let gap = crate::plan::has_counter(&req.label);
        match self.submit_held(&req, copies, seq).await {
            Ok((job, _, _)) => {
                let it = &mut st.items[pos];
                it.id = ItemId(format!("job:{}", job.0));
                it.prints = new_prints;
                it.armed.clear();
                if let Body::Label {
                    job: j,
                    copies: c,
                    request,
                    ..
                } = &mut it.body
                {
                    *j = job;
                    *c = copies;
                    let mut r = req;
                    r.options.copies = Some(copies);
                    *request = Some(r);
                }
            }
            Err(e) => {
                // The old job is gone and the new one was not made: the item is lost, as
                // documented. It is dropped from the queue so the list says what is true.
                st.items.remove(pos);
                self.touch(&mut st);
                drop(st);
                self.emit_changed().await;
                return Err(e);
            }
        }
        self.touch(&mut st);
        drop(st);
        self.emit_changed().await;
        Ok(CopiesChange { counter_gap: gap })
    }

    // ---- printing -------------------------------------------------------------------

    /// Print: release the items that are in the queue now, in queue order. Returns after one
    /// round; call [`pump`](Self::pump) to carry on.
    ///
    /// The release is one-shot: it covers the items listed at this moment and no item added
    /// later (those wait for their own call). A caller that asks a person first uses
    /// [`release_confirmed`](Self::release_confirmed), which also checks, under the queue's
    /// own lock, that the queue is still what the person was shown.
    ///
    /// # Errors
    /// Core and journal errors.
    #[cfg(any(test, feature = "test-util"))]
    pub async fn print_all(&self, scope: PrintScope) -> Result<(), BatchError> {
        {
            let mut st = self.inner.state.lock().await;
            Self::arm(&mut st, &scope);
            self.touch(&mut st);
        }
        self.pump().await
    }

    /// Mark the pending items in `scope` as released by the person (one-shot).
    fn arm(st: &mut State, scope: &PrintScope) {
        for it in &mut st.items {
            let picture_in_flight = it.state == ItemState::Running
                && matches!(&it.body, Body::Picture(p) if p.job.is_some());
            if !picture_in_flight
                && (it.released
                    || !matches!(it.state, ItemState::Pending | ItemState::AwaitingSecret))
            {
                continue;
            }
            let printers = Self::printers_of(it);
            match scope {
                PrintScope::All => it.armed.extend(printers),
                PrintScope::Printer(p) => {
                    if printers.contains(p) {
                        it.armed.insert(p.clone());
                    }
                }
            }
        }
    }

    /// Compare and release in one step: the queue is read under its own lock, `still_current`
    /// is asked about that reading (the items and the groups, as [`list`](Self::list) and
    /// [`groups`](Self::groups) give them), and only when it says yes are the items in
    /// `scope` released, once. When it says no nothing is released and the answer is
    /// [`ReleaseOutcome::Changed`]. An item added, changed or moved between the reading and
    /// the call is therefore never released unseen, and nothing stays switched on afterwards.
    ///
    /// # Errors
    /// Core and journal errors.
    pub async fn release_confirmed<F>(
        &self,
        scope: PrintScope,
        still_current: F,
    ) -> Result<ReleaseOutcome, BatchError>
    where
        F: FnOnce(&[QueueItem], &[QueueGroup]) -> bool,
    {
        {
            let mut st = self.inner.state.lock().await;
            self.refresh(&mut st).await?;
            let items = Self::snapshot(&st);
            let groups = self.groups_of(&st, &items).await;
            if !still_current(&items, &groups) {
                return Ok(ReleaseOutcome::Changed);
            }
            Self::arm(&mut st, &scope);
            self.touch(&mut st);
        }
        self.pump().await?;
        Ok(ReleaseOutcome::Released)
    }

    /// Compare and continue: as [`release_confirmed`](Self::release_confirmed), for
    /// [`resume_group`](Self::resume_group).
    ///
    /// # Errors
    /// Core errors.
    pub async fn resume_group_confirmed<F>(
        &self,
        printer: &PrinterId,
        still_current: F,
    ) -> Result<ReleaseOutcome, BatchError>
    where
        F: FnOnce(&[QueueItem], &[QueueGroup]) -> bool,
    {
        let mut st = self.inner.state.lock().await;
        self.refresh(&mut st).await?;
        let items = Self::snapshot(&st);
        let groups = self.groups_of(&st, &items).await;
        if !still_current(&items, &groups) {
            return Ok(ReleaseOutcome::Changed);
        }
        self.resume_locked(st, printer).await?;
        Ok(ReleaseOutcome::Released)
    }

    /// Pause every printer group. Items already printing finish.
    pub async fn pause_all(&self) {
        let mut st = self.inner.state.lock().await;
        for it in &mut st.items {
            it.armed.clear();
        }
        self.touch(&mut st);
        let printers: BTreeSet<PrinterId> = st.items.iter().flat_map(Self::printers_of).collect();
        for p in printers {
            let g = st.groups.entry(p.clone()).or_default();
            if g.pause.is_none() {
                g.pause = Some(GroupPause::User);
                self.emit(QueueEvent::GroupStateChanged { printer: p });
            }
        }
    }

    /// Continue a printer group after its pause: a failure is acknowledged, a
    /// roll is confirmed (the next item then counts as loaded), a person's pause is lifted.
    /// A group that waits for a secret goes on only when the value is supplied.
    ///
    /// # Errors
    /// Core errors.
    #[cfg(any(test, feature = "test-util"))]
    pub async fn resume_group(&self, printer: &PrinterId) -> Result<(), BatchError> {
        let st = self.inner.state.lock().await;
        self.resume_locked(st, printer).await
    }

    async fn resume_locked(
        &self,
        mut st: tokio::sync::MutexGuard<'_, State>,
        printer: &PrinterId,
    ) -> Result<(), BatchError> {
        // A held lane inside a running run.
        for it in &st.items {
            let run = match &it.body {
                Body::Pack { run } => Some(run),
                Body::SecretPack { run: Some(r), .. } => Some(r),
                _ => None,
            };
            if let Some(run) = run
                && run.held_printers().await.iter().any(|(p, _)| p == printer)
            {
                run.resume_printer(printer).await?;
            }
        }
        let pause = st.groups.get(printer).and_then(|g| g.pause.clone());
        match pause {
            None => {}
            Some(GroupPause::NeedsSecret { .. }) => return Ok(()),
            Some(p) => {
                if let GroupPause::MediaChange { item, size } = &p
                    && let Some(g) = st.groups.get_mut(printer)
                {
                    g.last_media = Some(Some(*size));
                    let _ = item;
                }
                if p == GroupPause::Error {
                    for it in &mut st.items {
                        if (matches!(it.state, ItemState::Failed) || it.printer_problem)
                            && Self::printers_of(it).contains(printer)
                        {
                            it.failure_acked = true;
                        }
                    }
                }
                if let Some(g) = st.groups.get_mut(printer) {
                    g.pause = None;
                }
                // Continuing releases the items waiting on the printer now (one-shot).
                Self::arm(&mut st, &PrintScope::Printer(printer.clone()));
            }
        }
        self.touch(&mut st);
        drop(st);
        self.emit(QueueEvent::GroupStateChanged {
            printer: printer.clone(),
        });
        self.pump().await
    }

    /// The person confirms that the secret of a queued pack may travel over a link that is not
    /// encrypted and authenticated, for the next release only. It also lifts a block that a
    /// missing confirmation caused.
    ///
    /// # Errors
    /// `InvalidSpec` for an unknown item or one that is not a queued secret pack.
    pub async fn confirm_secret_transport(&self, item: &ItemId) -> Result<(), BatchError> {
        let mut st = self.inner.state.lock().await;
        let Some(it) = st.items.iter_mut().find(|i| &i.id == item) else {
            return Err(BatchError::InvalidSpec { field: "item" });
        };
        let Body::SecretPack {
            opts, run: None, ..
        } = &mut it.body
        else {
            return Err(BatchError::InvalidSpec { field: "item" });
        };
        opts.secret_transport_ack = true;
        if it.blocked {
            it.blocked = false;
            it.released = false;
        }
        self.touch(&mut st);
        Ok(())
    }

    /// Make a failed picture wait again, keeping the copies already sent (Q16). A run is
    /// **not** resumed here: its unanswered chunks would be submitted without a confirmation
    /// token. A run goes on through its printer's confirmed `continue_group` (or the pack's own
    /// retry), and a label is added again.
    ///
    /// # Errors
    /// `InvalidSpec` for an unknown item (`item`), a run (`item-run`), a picture that is not
    /// failed (`item-not-failed`) or an expired secret picture (`must be added again`).
    pub async fn resume_item(&self, item: &ItemId) -> Result<(), BatchError> {
        let mut st = self.inner.state.lock().await;
        self.refresh(&mut st).await?;
        let Some(it) = st.items.iter_mut().find(|i| &i.id == item) else {
            return Err(BatchError::InvalidSpec { field: "item" });
        };
        match &it.body {
            Body::Pack { .. } | Body::SecretPack { run: Some(_), .. } => {
                return Err(BatchError::InvalidSpec { field: "item-run" });
            }
            Body::Picture(p) if p.expired => {
                return Err(BatchError::InvalidSpec {
                    field: "must be added again",
                });
            }
            // A failed picture waits again, keeping the copies already sent (Q16); its
            // printer's error pause is acknowledged with it, as by `print_all`.
            Body::Picture(p) if it.state == ItemState::Failed => {
                let printer = p.printer.clone();
                Self::retry_picture(it);
                if let Some(g) = st.groups.get_mut(&printer)
                    && g.pause == Some(GroupPause::Error)
                {
                    g.pause = None;
                }
            }
            Body::Picture(_) => {
                return Err(BatchError::InvalidSpec {
                    field: "item-not-failed",
                });
            }
            _ => {}
        }
        self.touch(&mut st);
        Ok(())
    }

    /// Make a failed picture wait again: its sent copies stay counted (Q16).
    fn retry_picture(it: &mut Item) {
        if matches!(&it.body, Body::Picture(p) if p.expired) {
            // An expired secret picture has no bytes: it must be added again.
            return;
        }
        it.armed.clear();
        it.failure = None;
        it.failure_acked = false;
        it.released = false;
        it.printer_problem = false;
        it.state = ItemState::Pending;
    }

    fn printers_of(it: &Item) -> Vec<PrinterId> {
        match &it.body {
            Body::Label { printer, .. } => vec![printer.clone()],
            Body::Picture(p) => vec![p.printer.clone()],
            Body::Pack { run } => run.shares().iter().map(|s| s.printer.clone()).collect(),
            Body::SecretPack { shares, .. } => shares.iter().map(|s| s.printer.clone()).collect(),
        }
    }

    /// First and last label size of `it` on `printer`, if known.
    fn media_on(it: &Item, printer: &PrinterId) -> (Option<MediaSize>, Option<MediaSize>) {
        match &it.body {
            Body::Label { size, .. } => (*size, *size),
            Body::Picture(p) => (Some(p.media), Some(p.media)),
            Body::Pack { run } => run
                .media_of(printer)
                .map_or((None, None), |(a, b)| (Some(a), Some(b))),
            Body::SecretPack { shares, .. } => shares
                .iter()
                .find(|s| &s.printer == printer)
                .map_or((None, None), |s| (Some(s.first_media), Some(s.last_media))),
        }
    }

    /// One round with the real clock.
    ///
    /// # Errors
    /// Core and journal errors.
    pub async fn pump(&self) -> Result<(), BatchError> {
        self.pump_at(Instant::now()).await
    }

    /// One round with `now` as the clock: expire waiting secrets, drive running runs, find
    /// failures and media changes, and release the items whose turn has come.
    ///
    /// # Errors
    /// Core and journal errors.
    pub async fn pump_at(&self, now: Instant) -> Result<(), BatchError> {
        let mut st = self.inner.state.lock().await;
        let mut changed = false;
        // A change a person sees (a pause, a failure, an expiry): raises the revision.
        let mut visible = false;
        // 1. drive the runs.
        for it in &st.items {
            if let Body::Pack { run } | Body::SecretPack { run: Some(run), .. } = &it.body
                && matches!(
                    run.state().await,
                    BatchState::Running | BatchState::Canceling
                )
            {
                run.drive().await?;
            }
        }
        self.refresh(&mut st).await?;
        // 2. expiry of secrets.
        let expired = self.expire(&mut st, now).await?;
        changed |= expired;
        visible |= expired;
        self.refresh(&mut st).await?;
        // 3. failures pause their printer group.
        let mut paused: Vec<PrinterId> = Vec::new();
        let mut unacked: BTreeMap<ItemId, Vec<PrinterId>> = BTreeMap::new();
        for it in &st.items {
            if it.state == ItemState::Failed && !it.failure_acked {
                let before = paused.len();
                match &it.body {
                    // Only the printers on which something failed.
                    Body::Pack { run } | Body::SecretPack { run: Some(run), .. } => {
                        let f = run.failed_printers().await;
                        if f.is_empty() {
                            paused.extend(Self::printers_of(it));
                        } else {
                            paused.extend(f);
                        }
                    }
                    _ => paused.extend(Self::printers_of(it)),
                }
                unacked.insert(it.id.clone(), paused[before..].to_vec());
            } else if it.printer_problem && !it.failure_acked {
                // A problem the printer reports (media out, cover open) takes the failure
                // path: its group waits for a person.
                paused.extend(Self::printers_of(it));
            }
        }
        for p in paused {
            let g = st.groups.entry(p.clone()).or_default();
            if g.pause.is_none() {
                g.pause = Some(GroupPause::Error);
                visible = true;
                self.emit(QueueEvent::GroupStateChanged { printer: p });
            }
        }
        // 4. release in order.
        let mut order: Vec<usize> = (0..st.items.len()).collect();
        order.sort_by_key(|&i| (st.items[i].seq, st.items[i].id.0.clone()));
        // Core prints nothing else on a printer whose job stopped in the middle, so nothing is
        // released behind a stranded one, wherever it stands in the order: a released item
        // could no longer be removed.
        let occupied: BTreeSet<PrinterId> = st
            .items
            .iter()
            .filter(|i| i.part().is_some_and(|part| part.holds_printer))
            .flat_map(Self::printers_of)
            .collect();
        let mut running_runs = 0usize;
        for it in &st.items {
            if let Body::Pack { run } | Body::SecretPack { run: Some(run), .. } = &it.body
                && it.state == ItemState::Running
                && !run.state().await.is_finished()
            {
                running_runs += 1;
            }
        }
        for (rank, &i) in order.iter().enumerate() {
            let item = &st.items[i];
            let between_picture_copies = item.state == ItemState::Running
                && matches!(&item.body, Body::Picture(p) if p.job.is_none());
            if item.released
                || !(matches!(item.state, ItemState::Pending | ItemState::AwaitingSecret)
                    || between_picture_copies)
            {
                continue;
            }
            if matches!(&st.items[i].body, Body::Picture(p) if p.expired) {
                continue;
            }
            let printers = Self::printers_of(&st.items[i]);
            let enabled = printers.iter().all(|p| st.items[i].armed.contains(p));
            if !enabled || printers.iter().any(|p| occupied.contains(p)) {
                continue;
            }
            // Every earlier item that shares a printer has ended on it.
            let mut blocked = false;
            for &j in &order[..rank] {
                let other = &st.items[j];
                let failed_on = unacked.get(&other.id);
                if other.state.ended() && failed_on.is_none() {
                    continue;
                }
                // An item that prints nothing is no obstacle.
                if other.state == ItemState::NotResumable {
                    continue;
                }
                // A failed item holds back only the printers it failed on.
                let theirs = failed_on
                    .cloned()
                    .unwrap_or_else(|| Self::printers_of(other));
                if printers.iter().any(|p| theirs.contains(p)) {
                    // An item that is still pending (not released) holds the printer back
                    // only when it is itself eligible; a pending item before us that has
                    // not been released yet blocks us (order is order).
                    blocked = true;
                    break;
                }
            }
            if blocked {
                continue;
            }
            // Group states: a paused group releases nothing.
            if printers
                .iter()
                .any(|p| st.groups.get(p).is_some_and(|g| g.pause.is_some()))
            {
                continue;
            }
            // A secret that has not been typed pauses the group naming the item.
            if matches!(&st.items[i].body, Body::SecretPack { plan, .. }
                if !matches!(plan.0.state(), crate::pack::PlanState::Ready))
            {
                let id = st.items[i].id.clone();
                for p in &printers {
                    let g = st.groups.entry(p.clone()).or_default();
                    g.pause = Some(GroupPause::NeedsSecret { item: id.clone() });
                    self.emit(QueueEvent::GroupStateChanged { printer: p.clone() });
                }
                changed = true;
                visible = true;
                continue;
            }
            // Media: another label size than the last one on a printer waits for the roll.
            let mut media_wait = false;
            for p in &printers {
                let (first, _) = Self::media_on(&st.items[i], p);
                let prev = st.groups.get(p).and_then(|g| g.last_media);
                if let Some(prev) = prev
                    && media_known_differs(prev, first)
                {
                    let id = st.items[i].id.clone();
                    let size = first.unwrap_or_default_size();
                    let g = st.groups.entry(p.clone()).or_default();
                    g.pause = Some(GroupPause::MediaChange { item: id, size });
                    self.emit(QueueEvent::GroupStateChanged { printer: p.clone() });
                    media_wait = true;
                }
            }
            if media_wait {
                changed = true;
                visible = true;
                continue;
            }
            // The active-run limit: the item waits, it is not refused.
            let is_run = !matches!(st.items[i].body, Body::Label { .. });
            if is_run && running_runs >= MAX_RUNNING_RUNS {
                continue;
            }
            let released = self.release(&mut st, i).await;
            if matches!(released, Ok(false)) {
                changed = true;
                visible = true;
                continue;
            }
            if let Err(e) = released {
                if matches!(st.items[i].body, Body::SecretPack { .. }) {
                    // One item that cannot start fails alone; the others go on.
                    let it = &mut st.items[i];
                    if let Body::SecretPack {
                        plan,
                        opts,
                        supplied_at,
                        ..
                    } = &mut it.body
                    {
                        plan.0.forget_secrets();
                        opts.secret_transport_ack = false;
                        *supplied_at = None;
                    }
                    it.armed.clear();
                    it.blocked = true;
                    it.released = true;
                    it.state = ItemState::Failed;
                    it.failure = Some(format!("{:?}", e.code()));
                    changed = true;
                    visible = true;
                    continue;
                }
                return Err(e);
            }
            if is_run {
                running_runs += 1;
            }
            for p in &printers {
                let (_, last) = Self::media_on(&st.items[i], p);
                st.groups.entry(p.clone()).or_default().last_media = Some(last);
            }
            changed = true;
        }
        if visible {
            self.touch(&mut st);
        }
        if changed {
            let n = st.items.len();
            drop(st);
            self.emit(QueueEvent::QueueChanged { items: n });
        }
        Ok(())
    }

    /// Release item `i`. `Ok(false)`: nothing was released (the item failed on its own).
    async fn release(&self, st: &mut State, i: usize) -> Result<bool, BatchError> {
        let seq = st.items[i].seq;
        let it = &mut st.items[i];
        match &mut it.body {
            Body::Label { job, released, .. } => {
                self.inner.manager.job(job).await?.release().await?;
                *released = true;
                it.waiting_since = None;
            }
            Body::Picture(p) => {
                let stem = p.stored.clone();
                let tag = it.id.as_str().trim_start_matches("pic:").to_owned();
                Self::submit_picture(&self.inner.manager, p, &tag, it.secret).await?;
                // The job is recorded before it is released: after a crash the queue finds
                // it and ends it, never sends it twice. A record that cannot be written
                // releases nothing: the held job is canceled and the picture fails.
                if let Some(stem) = &stem
                    && !Self::write_record(
                        self.inner.picture_store.get().map(PathBuf::as_path),
                        stem,
                        &it.title,
                        seq,
                        None,
                        p,
                        p.job,
                    )
                    .await
                {
                    Self::store_failed(&self.inner.manager, p, &mut it.failure).await;
                    it.armed.clear();
                    it.released = true;
                    it.state = ItemState::Failed;
                    return Ok(false);
                }
                if let Some(job) = p.job {
                    self.inner.manager.job(&job).await?.release().await?;
                }
                it.waiting_since = None;
            }
            Body::Pack { run } => {
                run.release().await?;
                run.drive().await?;
            }
            Body::SecretPack {
                plan,
                opts,
                run,
                supplied_at,
                ..
            } => {
                let mut o = *opts;
                o.start_mode = StartMode::Immediate;
                let r = self
                    .inner
                    .runs
                    .start_from(&mut plan.0, o, Some(seq))
                    .await?;
                r.drive().await?;
                *run = Some(r);
                *supplied_at = None;
            }
        }
        it.released = true;
        it.state = ItemState::Running;
        Ok(true)
    }

    /// Expire what waited too long. Returns whether anything changed.
    async fn expire(&self, st: &mut State, now: Instant) -> Result<bool, BatchError> {
        let mut changed = false;
        for it in &mut st.items {
            match &mut it.body {
                Body::SecretPack {
                    plan,
                    supplied_at,
                    opts,
                    run: None,
                    ..
                } => {
                    if supplied_at
                        .is_some_and(|t| now.saturating_duration_since(t) >= SECRET_EXPIRY)
                    {
                        // A secret is not kept to wait for a convenient moment.
                        plan.0.forget_secrets();
                        *supplied_at = None;
                        // The link confirmation is never remembered either.
                        opts.secret_transport_ack = false;
                        // The person's release went with the secret: a new value needs a new one.
                        it.armed.clear();
                        it.state = ItemState::AwaitingSecret;
                        changed = true;
                    }
                }
                Body::SecretPack { run: Some(run), .. } => {
                    // A paused run, or one that waits for a roll, expires: it is canceled and
                    // the item asks for the secret again (its plan was left awaiting it).
                    if run.expire_secrets(now).await? {
                        if let Body::SecretPack { opts, .. } = &mut it.body {
                            opts.secret_transport_ack = false;
                        }
                        it.released = false;
                        it.armed.clear();
                        it.state = ItemState::AwaitingSecret;
                        changed = true;
                    }
                }
                Body::Picture(p) if it.secret && !p.expired && !p.done => {
                    let waiting = match p.job {
                        None => true,
                        Some(job) => matches!(
                            self.inner.manager.job(&job).await?.info().await?.state,
                            JobState::Paused | JobState::Held | JobState::Reconnecting
                        ),
                    };
                    if waiting {
                        let since = *it.waiting_since.get_or_insert(now);
                        if now.saturating_duration_since(since) >= SECRET_EXPIRY {
                            if let Some(job) = p.job.take() {
                                self.inner.manager.job(&job).await?.cancel().await?;
                            }
                            // The picture is not kept to wait for a convenient moment.
                            p.png = Bytes::new();
                            p.expired = true;
                            it.waiting_since = None;
                            it.armed.clear();
                            it.state = ItemState::AwaitingSecret;
                            changed = true;
                        }
                    } else {
                        it.waiting_since = None;
                    }
                }
                Body::Label { job, .. } if it.secret => {
                    let info = self.inner.manager.job(job).await?.info().await?;
                    if matches!(
                        info.state,
                        JobState::Paused | JobState::Held | JobState::Reconnecting
                    ) {
                        let since = *it.waiting_since.get_or_insert(now);
                        if now.saturating_duration_since(since) >= SECRET_EXPIRY {
                            self.inner.manager.job(job).await?.cancel().await?;
                            it.waiting_since = None;
                            it.state = ItemState::AwaitingSecret;
                            changed = true;
                        }
                    } else {
                        it.waiting_since = None;
                    }
                }
                _ => {}
            }
        }
        // A run that expired returns to the plan: the item holds the plan again.
        for it in &mut st.items {
            if let Body::SecretPack { run, .. } = &mut it.body
                && it.state == ItemState::AwaitingSecret
                && let Some(r) = run.take()
            {
                let _ = self.inner.runs.delete(r.id()).await;
            }
        }
        Ok(changed)
    }

    async fn held_items(&self) -> BTreeSet<ItemId> {
        let st = self.inner.state.lock().await;
        let mut out = BTreeSet::new();
        for it in &st.items {
            if let Body::Pack { run } | Body::SecretPack { run: Some(run), .. } = &it.body
                && !run.held_printers().await.is_empty()
            {
                out.insert(it.id.clone());
            }
        }
        out
    }

    /// Drive the queue until nothing more can happen without a person: every item is
    /// ended, pending behind a pause, or waiting for a secret or a roll. Waits for core's
    /// events between rounds, with a short real-time fallback.
    ///
    /// # Errors
    /// Core and journal errors.
    pub async fn settle(&self) -> Result<(), BatchError> {
        let mut events = self.inner.manager.events();
        let mut quiet = 0u32;
        let mut last: Option<Vec<(ItemId, ItemState)>> = None;
        for _ in 0..20_000 {
            self.pump().await?;
            let now: Vec<(ItemId, ItemState)> = self
                .list()
                .await?
                .into_iter()
                .map(|i| (i.id, i.state))
                .collect();
            // A run that waits for a roll is waiting for a person, not busy.
            let held = self.held_items().await;
            let busy = now
                .iter()
                .any(|(id, s)| *s == ItemState::Running && !held.contains(id));
            if !busy && last.as_ref() == Some(&now) {
                quiet += 1;
                if quiet >= 2 {
                    return Ok(());
                }
            } else {
                quiet = 0;
            }
            last = Some(now);
            let _ =
                tokio::time::timeout(std::time::Duration::from_millis(100), events.recv()).await;
        }
        Ok(())
    }
}

trait UnknownSize {
    fn unwrap_or_default_size(self) -> MediaSize;
}

impl UnknownSize for Option<MediaSize> {
    fn unwrap_or_default_size(self) -> MediaSize {
        self.unwrap_or(MediaSize {
            width: reyin_model::units::Um(0),
            length: None,
        })
    }
}
