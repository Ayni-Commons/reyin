//! The web print queue (decision D2, packet P4).
//!
//! [`WebQueue`] is the **web (wasm) owner** of the print queue contract
//! ([`reyin_model::queue::PrintQueueContract`], behaviours Q1 to Q19).
//! The desktop owner is the core `QueueService`; exactly one
//! owner exists per build target, and both pass the same conformance suite
//! (`crates/reyin-queue-conformance`). The module path is the old one on purpose: the pure
//! `PrintQueue` that used to live here became this owner, so the editor's call sites kept
//! their home.
//!
//! What the web can do is declared honestly in [`WebQueue::capabilities`]: picture items,
//! per-printer pause, roll changes and crash recovery (the list survives a page reload and
//! comes back idle, Q2, with a bumped revision so an old token cannot release it). It cannot
//! keep a secret off the browser's storage, so `secret_items`, `labels`, `packs` and `batches`
//! are missing, and native confirmation (`confirm_native`) is missing (the browser's own
//! `window.confirm` is the confirmation). A copy in flight when the tab closes is ambiguous:
//! it waits again and may already have printed, so the person is told to check the last label.
//!
//! Structure:
//!
//! - The queue state is owned here only (`State`): items in queue order, per-printer roll
//!   memory, group pauses and the revision. Every visible change raises the revision
//!   (`WebQueue::touch`); the progress of a released share (`sent`, `Pending` to `Running`
//!   to `Completed`) does not.
//! - A release ([`WebQueue::print_all`], [`WebQueue::continue_group`]) only **arms** items;
//!   it never sends. The caller drives [`WebQueue::next_copy`] and reports back with
//!   [`WebQueue::copy_sent`] or [`WebQueue::copy_failed`]. That keeps the sender outside the
//!   wasm-agnostic core while the queue alone decides what may go out, in which order, and
//!   with which resolved adjustments (Q1, Q3, Q9, Q10). `reyin-editor-ui`'s browser branch
//!   owns the one loop that sends, with the existing WebUSB / print-server path.
//! - [`PrinterRanges`] is the queue's only outside input: the tear-off and media-offset
//!   ranges of a printer, read when the copy is about to go out, so [`PrintAdjust::resolve`]
//!   sees the release-time ranges (Q10). A printer without ranges gets no offsets.
//!
//! Limits (Q8): 100 items, 1 to 99 copies, 2 MiB per picture, 3 MiB in all.
//!
//! The stored form is v2 ([`WebQueue::to_json`]); a v1 value (the old `PrintQueue`) is
//! refused as [`QueueLoadError::OldVersion`] so the browser branch discards it with a notice
//! instead of guessing.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::pin::Pin;
use std::rc::{Rc, Weak};
use std::task::{Context, Poll, Waker};

use futures_core::Stream;
use reyin_model::capabilities::IntRange;
use reyin_model::ids::PrinterId;
use reyin_model::media::MediaSize;
use reyin_model::queue::{
    ConfirmationToken, CopiesChange, GroupPause, GroupState, PictureJob, PrintAdjust,
    PrintQueueContract, PrintScope, QueueCapabilities, QueueError, QueueEvent, QueueEvents,
    QueueGroup, QueueItem, QueueItemId, QueueItemKind, QueueItemState, QueueLimit, QueueRevision,
    QueueShare, QueueTotals, ReleaseOutcome, ResolvedAdjust,
};
use reyin_model::units::{Dpi, Um};
use serde::{Deserialize, Serialize};

/// The most items the queue holds.
pub const MAX_JOBS: usize = 100;
/// The fewest copies of one job.
pub const MIN_COPIES: u32 = 1;
/// The most copies of one job.
pub const MAX_COPIES: u32 = 99;
/// The largest picture one job may carry (bytes).
pub const MAX_SNAPSHOT_BYTES: usize = 2 * 1024 * 1024;
/// The most picture bytes the whole queue may carry, so the stored queue fits the browser's
/// storage as well as a file.
pub const MAX_TOTAL_BYTES: usize = 3 * 1024 * 1024;
/// The longest stored queue text read back (bytes): every picture as base64 plus the rest of
/// the job records.
pub const MAX_STORED_BYTES: usize = MAX_TOTAL_BYTES / 3 * 4 + 512 * 1024;
/// The longest label or printer name kept (characters).
const MAX_NAME: usize = 120;
/// A local reason that can be written to storage under Q12 and Q18.
const COPY_FAILED: &str = "The printer could not send this copy.";
/// The longest printer choice kept (bytes); longer is refused.
const MAX_PRINTER: usize = 600;
/// The stored format's version.
const VERSION: u32 = 2;
/// How many events one subscriber may fall behind before it is told to read the queue again.
const EVENT_CAP: usize = 256;

/// The per-job adjustments, in micrometres (what the Print screen calls the printer settings),
/// exactly as they were when the job was chosen. The queue resolves them at release
/// ([`PrintAdjust::resolve`], Q10).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobOptions {
    /// Extra feed after the label.
    pub extra_feed_um: i32,
    /// Move the image right.
    pub shift_right_um: i32,
    /// Move the image down.
    pub shift_down_um: i32,
}

/// A label as the Print screen chose it, before it becomes a queue item.
///
/// This is the Print screen's own value, not queue state: desktop hands it to the core queue
/// as a `PictureRequest`, the web build to [`WebQueue::add_picture`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewJob {
    /// The label's name, for the list.
    pub name: String,
    /// The printer the job is for (the app's own choice text).
    pub printer: String,
    /// The printer's name, for the list.
    pub printer_name: String,
    /// Label width in micrometres.
    pub width_um: i32,
    /// Label length in micrometres; `None` for continuous stock.
    pub length_um: Option<i32>,
    /// The resolution the picture was drawn at.
    pub dpi: u16,
    /// How many copies to print.
    pub copies: u32,
    /// The adjustments to send with every copy.
    pub options: JobOptions,
    /// The rendered label (PNG bytes), frozen when the job was added.
    pub snapshot: Vec<u8>,
}

/// "1 copy" or "4 copies".
pub fn copies_text(copies: u32) -> String {
    if copies == 1 {
        "1 copy".to_string()
    } else {
        format!("{copies} copies")
    }
}

/// A label size in words: "100 × 150 mm" or "62 mm wide, continuous".
pub fn size_text(width_um: i32, length_um: Option<i32>) -> String {
    let mm = |um: i32| {
        let text = format!("{:.2}", f64::from(um) / 1000.0);
        text.trim_end_matches('0').trim_end_matches('.').to_string()
    };
    match length_um {
        Some(length) => format!("{} × {} mm", mm(width_um), mm(length)),
        None => format!("{} mm wide, continuous", mm(width_um)),
    }
}

/// The tears-off and media-offset ranges a printer reports, read when a copy is about to go
/// out (Q10). Implemented by the editor's browser branch from the device profile (WebUSB) and
/// by the conformance suite's fake printer.
pub trait PrinterRanges {
    /// The printer's (tear-off, media-offset) ranges, either of them absent when the printer
    /// reports none.
    fn ranges(&self, printer: &PrinterId) -> (Option<IntRange>, Option<IntRange>);
}

/// A queue with no printer ranges: no offsets are ever sent, which is also what a print
/// server reports.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoRanges;

impl PrinterRanges for NoRanges {
    fn ranges(&self, _printer: &PrinterId) -> (Option<IntRange>, Option<IntRange>) {
        (None, None)
    }
}

/// Why a stored queue could not be read back. Nothing is guessed and nothing is sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum QueueLoadError {
    /// The value was written by the old `PrintQueue` (version 1). Its entries are not carried
    /// over: the person is told and the queue starts empty.
    #[error("the stored queue is from an older version and was cleared")]
    OldVersion,
    /// The value is damaged, from a newer version, or over the limits.
    #[error("the stored queue is damaged or from a newer version")]
    Damaged,
}

/// One copy the caller should send, with its adjustments already resolved against the
/// printer's release-time ranges (Q10).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct WebCopy {
    /// The item.
    pub item: QueueItemId,
    /// The printer.
    pub printer: PrinterId,
    /// The PNG bytes.
    pub png: Vec<u8>,
    /// The label size.
    pub media: MediaSize,
    /// The resolution the picture was drawn at.
    pub dpi: Dpi,
    /// Copies already sent before this one.
    pub sent: u32,
    /// Copies the item has.
    pub of: u32,
    /// What to send with this copy (already resolved).
    pub adjust: ResolvedAdjust,
}

/// What the caller should do next (Q9: the caller is the loop that owns the transport).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WebStep {
    /// Send one copy, then report [`WebQueue::copy_sent`] or [`WebQueue::copy_failed`].
    Send(WebCopy),
    /// Nothing may be sent without a person: idle, paused, waiting for a roll, or not armed.
    Stop,
}

/// One queue item.
#[derive(Clone, Debug)]
struct Item {
    id: String,
    printer: PrinterId,
    title: String,
    media: MediaSize,
    dpi: Dpi,
    adjust: PrintAdjust,
    copies: u32,
    sent: u32,
    /// The PNG bytes, as rendered.
    png: Vec<u8>,
    state: QueueItemState,
    failure: Option<String>,
    secret: bool,
    /// A person released it; its remaining copies may go out without a new token (Q1).
    armed: bool,
}

impl Item {
    fn share(&self) -> QueueShare {
        QueueShare::new(self.printer.clone(), u64::from(self.copies), self.state)
            .with_sent(u64::from(self.sent))
    }

    fn view(&self) -> QueueItem {
        // The view types of `reyin-model` are `#[non_exhaustive]`, so they are built with
        // their constructors and `with_*` methods.
        let mut item = QueueItem::new(
            QueueItemId(self.id.clone()),
            QueueItemKind::Picture,
            self.title.clone(),
            self.state,
        )
        .with_copies(self.copies)
        .with_shares(vec![self.share()]);
        if let Some(reason) = &self.failure {
            item = item.with_failure(reason.clone());
        }
        item.with_secret(self.secret)
    }
}

/// The queue state the owner holds. Nothing else holds queue state.
#[derive(Debug, Default)]
struct State {
    /// The items, in queue order.
    items: Vec<Item>,
    /// The next item id.
    next_id: u64,
    /// The revision a confirmation token carries (Q1, Q15).
    revision: u64,
    /// The printers that wait for a person, and why.
    paused: BTreeMap<PrinterId, GroupPause>,
    /// The label size last sent (or noted) on each printer: the roll question starts here (Q5).
    loaded: BTreeMap<PrinterId, MediaSize>,
}

/// One subscriber's log of queue events.
#[derive(Debug, Default)]
struct EventLog {
    events: VecDeque<QueueEvent>,
    lagged: bool,
    /// The task waiting for the next event, woken by [`Events::emit`].
    waker: Option<Waker>,
}

/// The queue's subscribers. A subscriber that falls behind is told to read the queue again
/// (Q17) instead of losing its way silently.
#[derive(Debug, Default)]
struct Events {
    subscribers: RefCell<Vec<Weak<RefCell<EventLog>>>>,
}

impl Events {
    fn subscribe(&self) -> QueueEvents {
        let log = Rc::new(RefCell::new(EventLog::default()));
        self.subscribers.borrow_mut().push(Rc::downgrade(&log));
        Box::pin(LogStream { log })
    }

    fn emit(&self, event: QueueEvent) {
        // Wake after the borrows end: a waker that polls synchronously would otherwise re-enter
        // `poll_next` while its log is borrowed.
        let mut wakers: Vec<Waker> = Vec::new();
        {
            let mut subscribers = self.subscribers.borrow_mut();
            subscribers.retain(|weak| {
                let Some(log) = weak.upgrade() else {
                    return false;
                };
                let mut log = log.borrow_mut();
                if log.events.len() >= EVENT_CAP {
                    log.events.clear();
                    log.lagged = true;
                }
                log.events.push_back(event.clone());
                if let Some(waker) = log.waker.take() {
                    wakers.push(waker);
                }
                true
            });
        }
        for waker in wakers {
            waker.wake();
        }
    }
}

/// A subscriber's view of the event log.
struct LogStream {
    log: Rc<RefCell<EventLog>>,
}

impl Stream for LogStream {
    type Item = QueueEvent;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut log = self.log.borrow_mut();
        if log.lagged {
            log.lagged = false;
            log.waker = None;
            return Poll::Ready(Some(QueueEvent::Resync));
        }
        match log.events.pop_front() {
            Some(event) => {
                log.waker = None;
                Poll::Ready(Some(event))
            }
            None => {
                // An emission between this check and the caller going to sleep cannot be lost:
                // `emit` takes this waker and wakes the task, so it polls again.
                log.waker = Some(cx.waker().clone());
                Poll::Pending
            }
        }
    }
}

/// The web owner of the print queue contract (D2).
pub struct WebQueue {
    state: RefCell<State>,
    ranges: Rc<dyn PrinterRanges>,
    events: Events,
}

impl fmt::Debug for WebQueue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let state = self.state.borrow();
        f.debug_struct("WebQueue")
            .field("items", &state.items.len())
            .field("revision", &state.revision)
            .finish()
    }
}

impl Default for WebQueue {
    fn default() -> Self {
        Self::new()
    }
}

impl WebQueue {
    /// An empty queue that sends no offsets (no printer ranges are known).
    pub fn new() -> Self {
        Self::with_ranges(Rc::new(NoRanges))
    }

    /// An empty queue whose adjustments are resolved against `ranges` at release (Q10).
    pub fn with_ranges(ranges: Rc<dyn PrinterRanges>) -> Self {
        Self {
            state: RefCell::new(State::default()),
            ranges,
            events: Events::default(),
        }
    }

    /// What this owner supports (Q11). Pictures, per-printer pause, roll changes and crash
    /// recovery; no secrets, labels, packs, batches, counters or native confirmation. A reloaded
    /// queue is idle (Q2), and its revision is bumped so a token minted before the reload cannot
    /// release after it (Q15).
    pub fn capabilities(&self) -> QueueCapabilities {
        QueueCapabilities::none()
            .with_pictures(true)
            .with_per_printer_pause(true)
            .with_roll_change(true)
            .with_crash_recovery(true)
    }

    /// The queue revision (Q1, Q15).
    pub fn revision(&self) -> QueueRevision {
        QueueRevision(self.state.borrow().revision)
    }

    fn touch(&self) -> QueueRevision {
        let (revision, items) = {
            let mut state = self.state.borrow_mut();
            state.revision = state.revision.saturating_add(1);
            (QueueRevision(state.revision), state.items.len())
        };
        self.events
            .emit(QueueEvent::QueueChanged { items, revision });
        revision
    }

    fn emit(&self, event: QueueEvent) {
        self.events.emit(event);
    }

    fn index_of(state: &State, item: &QueueItemId) -> Result<usize, QueueError> {
        state
            .items
            .iter()
            .position(|i| i.id == item.0)
            .ok_or_else(|| QueueError::UnknownItem { item: item.clone() })
    }

    /// The items in queue order.
    pub fn list(&self) -> Result<Vec<QueueItem>, QueueError> {
        Ok(self.state.borrow().items.iter().map(Item::view).collect())
    }

    /// The items grouped by printer, each group in queue order (Q3).
    pub fn groups(&self) -> Result<Vec<QueueGroup>, QueueError> {
        let state = self.state.borrow();
        Ok(groups_of(&state))
    }

    /// Totals and the current revision.
    pub fn totals(&self) -> Result<QueueTotals, QueueError> {
        let state = self.state.borrow();
        let mut sent_prints = 0u64;
        let mut pending_prints = 0u64;
        let mut failed = 0usize;
        for item in &state.items {
            sent_prints = sent_prints.saturating_add(u64::from(item.sent));
            if !item.state.ended() {
                let prints = u64::from(item.copies);
                pending_prints =
                    pending_prints.saturating_add(prints.saturating_sub(u64::from(item.sent)));
            }
            if item.state == QueueItemState::Failed {
                failed += 1;
            }
        }
        Ok(QueueTotals::new(
            QueueRevision(state.revision),
            state.items.len(),
            pending_prints,
            sent_prints,
            failed,
        ))
    }

    /// Keep a rendered picture for later. Nothing is sent until a confirmed release (Q1).
    ///
    /// A picture that shows a secret value (`PictureJob::contains_secrets`) is kept in this
    /// process only and never written to storage; the person is refused before it gets here
    /// (`secret_items` is not declared, Q11).
    pub fn add_picture(&self, job: PictureJob) -> Result<QueueItemId, QueueError> {
        if !(MIN_COPIES..=MAX_COPIES).contains(&job.copies) {
            return Err(QueueError::TooLarge {
                limit: QueueLimit::Copies,
            });
        }
        if job.png.len() > MAX_SNAPSHOT_BYTES {
            return Err(QueueError::TooLarge {
                limit: QueueLimit::PictureBytes,
            });
        }
        if job.printer.0.trim().is_empty() || job.printer.0.len() > MAX_PRINTER {
            return Err(QueueError::InvalidState {
                reason: "no printer is chosen".to_string(),
            });
        }
        if job.media_size.width.0 <= 0 || job.media_size.length.is_some_and(|l| l.0 <= 0) {
            return Err(QueueError::InvalidState {
                reason: "its size is not valid".to_string(),
            });
        }
        let mut state = self.state.borrow_mut();
        if state.items.len() >= MAX_JOBS || state.next_id >= u64::MAX - 1 {
            return Err(QueueError::TooLarge {
                limit: QueueLimit::Items,
            });
        }
        let total: usize = state.items.iter().map(|i| i.png.len()).sum();
        if total.saturating_add(job.png.len()) > MAX_TOTAL_BYTES {
            return Err(QueueError::TooLarge {
                limit: QueueLimit::Spool,
            });
        }
        let id = state.next_id.max(1);
        state.next_id = id.saturating_add(1);
        let title = clip(&job.title, MAX_NAME);
        state.items.push(Item {
            id: format!("q{id}"),
            printer: job.printer,
            title: if title.is_empty() {
                "Label".to_string()
            } else {
                title
            },
            media: job.media_size,
            dpi: job.dpi,
            adjust: job.adjust,
            copies: job.copies,
            sent: 0,
            png: job.png.to_vec(),
            state: QueueItemState::Pending,
            failure: None,
            secret: job.contains_secrets,
            armed: false,
        });
        let item = QueueItemId(format!("q{id}"));
        drop(state);
        self.touch();
        Ok(item)
    }

    /// Move `item` before `before` (`None`: the end of its printer group). Only items not
    /// started move (Q3).
    pub fn move_item(
        &self,
        item: &QueueItemId,
        before: Option<&QueueItemId>,
    ) -> Result<(), QueueError> {
        let mut state = self.state.borrow_mut();
        let index = Self::index_of(&state, item)?;
        if state.items[index].state != QueueItemState::Pending || state.items[index].sent != 0 {
            return Err(QueueError::InvalidState {
                reason: "an item that has started cannot move".to_string(),
            });
        }
        let printer = state.items[index].printer.clone();
        let destination = before
            .map(|before| {
                let at = Self::index_of(&state, before)?;
                if at == index || state.items[at].printer != printer {
                    return Err(QueueError::InvalidState {
                        reason: "choose another item on the same printer".to_string(),
                    });
                }
                Ok(at)
            })
            .transpose()?;
        let mut moved = state.items.remove(index);
        let insert_at = destination.map_or_else(
            || {
                state
                    .items
                    .iter()
                    .rposition(|i| i.printer == printer)
                    .map_or(state.items.len(), |at| at + 1)
            },
            |at| at - usize::from(at > index),
        );
        moved.armed = false;
        state.items.insert(insert_at, moved);
        drop(state);
        self.touch();
        Ok(())
    }

    /// Change the copies of a picture item (Q7).
    pub fn set_copies(&self, item: &QueueItemId, copies: u32) -> Result<CopiesChange, QueueError> {
        let mut state = self.state.borrow_mut();
        let index = Self::index_of(&state, item)?;
        let entry = &mut state.items[index];
        if !matches!(
            entry.state,
            QueueItemState::Pending | QueueItemState::Failed
        ) {
            return Err(QueueError::InvalidState {
                reason: "its copies cannot change now".to_string(),
            });
        }
        if !(MIN_COPIES..=MAX_COPIES).contains(&copies) {
            return Err(QueueError::TooLarge {
                limit: QueueLimit::Copies,
            });
        }
        if u64::from(copies) < u64::from(entry.sent) {
            return Err(QueueError::CopiesBelowSent {
                asked: copies,
                sent: u64::from(entry.sent),
            });
        }
        if entry.copies == copies {
            return Ok(CopiesChange::new());
        }
        entry.copies = copies;
        entry.armed = false;
        if entry.sent == copies {
            entry.state = QueueItemState::Completed;
            entry.failure = None;
        }
        drop(state);
        self.touch();
        Ok(CopiesChange::new())
    }

    /// Remove an item (a copy in flight finishes first, Q6).
    pub fn remove(&self, item: &QueueItemId) -> Result<(), QueueError> {
        let mut state = self.state.borrow_mut();
        let index = Self::index_of(&state, item)?;
        if state.items[index].state == QueueItemState::Running {
            return Err(QueueError::InvalidState {
                reason: "it is printing".to_string(),
            });
        }
        let removed = state.items.remove(index);
        let printer = removed.printer.clone();
        // A roll pause that was about this item has lost its reason: the printer still waits
        // for a person, but as a plain pause.
        let about_removed = matches!(
            state.paused.get(&printer),
            Some(GroupPause::RollChange { item, .. }) if item.0 == removed.id
        );
        if about_removed {
            state.paused.insert(printer.clone(), GroupPause::User);
        }
        if !state.items.iter().any(|i| i.printer == printer) {
            state.paused.remove(&printer);
        }
        drop(state);
        self.touch();
        Ok(())
    }

    /// Remove every item not in flight; a copy in flight finishes and its group then waits
    /// for a person (Q6).
    pub fn clear(&self) -> Result<(), QueueError> {
        let mut paused: Vec<PrinterId> = Vec::new();
        {
            let mut state = self.state.borrow_mut();
            state.items.retain(|i| i.state == QueueItemState::Running);
            for item in &mut state.items {
                item.armed = false;
            }
            let printers: Vec<PrinterId> = state.items.iter().map(|i| i.printer.clone()).collect();
            for printer in printers {
                if !state.paused.contains_key(&printer) {
                    state.paused.insert(printer.clone(), GroupPause::User);
                }
                paused.push(printer);
            }
            let keep: Vec<PrinterId> = state.items.iter().map(|i| i.printer.clone()).collect();
            state.paused.retain(|printer, _| keep.contains(printer));
        }
        self.touch();
        for printer in paused {
            self.emit(QueueEvent::GroupStateChanged { printer });
        }
        Ok(())
    }

    /// Remove every completed item.
    pub fn clear_done(&self) -> Result<(), QueueError> {
        let removed = {
            let mut state = self.state.borrow_mut();
            let before = state.items.len();
            state.items.retain(|i| i.state != QueueItemState::Completed);
            if before == state.items.len() {
                false
            } else {
                // A printer whose last item is gone keeps no pause or roll note: the next item
                // must not start paused or skip its roll question because of cleared items.
                let keep: Vec<PrinterId> = state.items.iter().map(|i| i.printer.clone()).collect();
                state.paused.retain(|printer, _| keep.contains(printer));
                state.loaded.retain(|printer, _| keep.contains(printer));
                true
            }
        };
        if removed {
            self.touch();
        }
        Ok(())
    }

    /// Pause every printer group after the copy in flight and withdraw every unused release
    /// (Q6).
    pub fn pause_all(&self) -> Result<(), QueueError> {
        let printers = {
            let mut state = self.state.borrow_mut();
            for item in &mut state.items {
                if item.state != QueueItemState::Running {
                    item.armed = false;
                }
            }
            let mut printers: Vec<PrinterId> = Vec::new();
            for item in &state.items {
                if !printers.contains(&item.printer) {
                    printers.push(item.printer.clone());
                }
            }
            for printer in &printers {
                state
                    .paused
                    .entry(printer.clone())
                    .or_insert(GroupPause::User);
            }
            printers
        };
        self.touch();
        for printer in printers {
            self.emit(QueueEvent::GroupStateChanged { printer });
        }
        Ok(())
    }

    /// Pause one printer group and withdraw its unused releases (Q6).
    pub fn pause_group(&self, printer: &PrinterId) -> Result<(), QueueError> {
        {
            let mut state = self.state.borrow_mut();
            for item in &mut state.items {
                if &item.printer == printer && item.state != QueueItemState::Running {
                    item.armed = false;
                }
            }
            state
                .paused
                .entry(printer.clone())
                .or_insert(GroupPause::User);
        }
        self.touch();
        self.emit(QueueEvent::GroupStateChanged {
            printer: printer.clone(),
        });
        Ok(())
    }

    /// Make a failed item wait again, keeping the copies already sent (Q16). Its printer's
    /// error pause is acknowledged with it, as by a release.
    pub fn resume_item(&self, item: &QueueItemId) -> Result<(), QueueError> {
        let printer = {
            let mut state = self.state.borrow_mut();
            let index = Self::index_of(&state, item)?;
            if state.items[index].state != QueueItemState::Failed {
                return Err(QueueError::InvalidState {
                    reason: "it has not failed".to_string(),
                });
            }
            state.items[index].state = QueueItemState::Pending;
            state.items[index].failure = None;
            state.items[index].armed = false;
            let printer = state.items[index].printer.clone();
            if state.paused.get(&printer) == Some(&GroupPause::Error) {
                state.paused.remove(&printer);
            }
            printer
        };
        self.touch();
        self.emit(QueueEvent::GroupStateChanged { printer });
        Ok(())
    }

    /// Release the items in scope, once, if the queue is still at the confirmed revision
    /// (Q1). Only arms them: no copy is sent until the caller drives [`Self::next_copy`].
    pub fn print_all(
        &self,
        scope: PrintScope,
        confirmation: ConfirmationToken,
    ) -> Result<ReleaseOutcome, QueueError> {
        let scope = match scope {
            PrintScope::All => Scope::All,
            PrintScope::Printer(printer) => Scope::Printer(printer),
            // `PrintScope` is `#[non_exhaustive]`: an unknown scope is refused, never widened
            // to every printer.
            _ => {
                return Err(QueueError::Unsupported {
                    feature: "scope".to_string(),
                });
            }
        };
        let mut visible = false;
        {
            let mut state = self.state.borrow_mut();
            if confirmation.revision != QueueRevision(state.revision) {
                return Ok(ReleaseOutcome::Changed);
            }
            let mut acknowledged: Vec<PrinterId> = Vec::new();
            for item in &mut state.items {
                if !scope.covers(&item.printer) {
                    continue;
                }
                match item.state {
                    QueueItemState::Failed if item.sent < item.copies => {
                        // A failed picture is tried again by a release, keeping its sent
                        // copies (Q16), and its printer's error pause is acknowledged.
                        item.state = QueueItemState::Pending;
                        item.failure = None;
                        item.armed = true;
                        acknowledged.push(item.printer.clone());
                        visible = true;
                    }
                    // Arming is visible: the group turns Running in `groups()`, so an old
                    // token must not survive it (Q15). Already-armed items are progress only.
                    QueueItemState::Pending if !item.armed && item.sent < item.copies => {
                        item.armed = true;
                        visible = true;
                    }
                    _ => {}
                }
            }
            for printer in acknowledged {
                if state.paused.get(&printer) == Some(&GroupPause::Error) {
                    state.paused.remove(&printer);
                }
            }
        }
        if visible {
            self.touch();
        }
        Ok(ReleaseOutcome::Released)
    }

    /// Continue a paused printer group if the queue is still at the confirmed revision. On a
    /// roll pause this is the person's roll confirmation (Q5).
    pub fn continue_group(
        &self,
        printer: &PrinterId,
        confirmation: ConfirmationToken,
    ) -> Result<ReleaseOutcome, QueueError> {
        {
            let mut state = self.state.borrow_mut();
            if confirmation.revision != QueueRevision(state.revision) {
                return Ok(ReleaseOutcome::Changed);
            }
            if let Some(pause) = state.paused.remove(printer)
                && let GroupPause::RollChange { size, .. } = pause
            {
                // The person says this size is loaded now: the next item of another size
                // will ask again (Q5).
                state.loaded.insert(printer.clone(), size);
            }
            for item in &mut state.items {
                if &item.printer == printer && item.state == QueueItemState::Pending {
                    item.armed = true;
                }
            }
        }
        self.touch();
        self.emit(QueueEvent::GroupStateChanged {
            printer: printer.clone(),
        });
        Ok(ReleaseOutcome::Released)
    }

    /// Record that `size` is now loaded on `printer` (the roll the person confirmed, Q5).
    pub fn note_loaded(&self, printer: &PrinterId, size: MediaSize) -> Result<(), QueueError> {
        self.state.borrow_mut().loaded.insert(printer.clone(), size);
        Ok(())
    }

    /// What to send next, or [`WebStep::Stop`]. The caller sends exactly one copy and reports
    /// back; the queue marks the item `Running` here.
    pub fn next_copy(&self) -> WebStep {
        let mut paused_for_roll: Vec<PrinterId> = Vec::new();
        let mut step = WebStep::Stop;
        {
            let mut state = self.state.borrow_mut();
            let printers: Vec<PrinterId> = printers_in_order(&state.items);
            for printer in printers {
                if state.paused.contains_key(&printer) {
                    continue;
                }
                let Some(index) = state.items.iter().position(|item| {
                    item.printer == printer
                        && matches!(
                            item.state,
                            QueueItemState::Pending | QueueItemState::Running
                        )
                }) else {
                    continue;
                };
                if !state.items[index].armed
                    || state.items[index].sent >= state.items[index].copies
                    || state.items[index].state != QueueItemState::Pending
                {
                    continue;
                }
                let first = state.items[index].sent == 0;
                let media = state.items[index].media;
                if first
                    && let Some(previous) = state.loaded.get(&printer).copied()
                    && previous != media
                {
                    // Another label size is loaded: only this group waits for the roll (Q5).
                    let id = state.items[index].id.clone();
                    state.paused.insert(
                        printer.clone(),
                        GroupPause::RollChange {
                            item: QueueItemId(id),
                            size: media,
                        },
                    );
                    paused_for_roll.push(printer);
                    continue;
                }
                state.items[index].state = QueueItemState::Running;
                let item = &state.items[index];
                let (tear, offset) = self.ranges.ranges(&printer);
                step = WebStep::Send(WebCopy {
                    item: QueueItemId(item.id.clone()),
                    printer: printer.clone(),
                    png: item.png.clone(),
                    media: item.media,
                    dpi: item.dpi,
                    sent: item.sent,
                    of: item.copies,
                    adjust: item.adjust.resolve(tear, offset),
                });
                break;
            }
        }
        if !paused_for_roll.is_empty() {
            self.touch();
            for printer in paused_for_roll {
                self.emit(QueueEvent::GroupStateChanged { printer });
            }
        }
        step
    }

    /// One copy of `item` on `printer` left the app: count it and move on (Q7, Q9).
    pub fn copy_sent(&self, item: &QueueItemId, printer: &PrinterId) {
        let sent = {
            let mut state = self.state.borrow_mut();
            let Ok(index) = Self::index_of(&state, item) else {
                return;
            };
            if &state.items[index].printer != printer {
                return;
            }
            let entry = &mut state.items[index];
            if entry.state != QueueItemState::Running {
                return;
            }
            entry.sent = entry.sent.saturating_add(1).min(entry.copies);
            entry.state = if entry.sent >= entry.copies {
                QueueItemState::Completed
            } else {
                QueueItemState::Pending
            };
            if entry.state == QueueItemState::Completed {
                entry.armed = false;
            }
            let (sent, media) = (entry.sent, entry.media);
            state.loaded.insert(printer.clone(), media);
            sent
        };
        self.emit(QueueEvent::CopySent {
            item: item.clone(),
            printer: printer.clone(),
            sent: u64::from(sent),
        });
    }

    /// A copy of `item` on `printer` failed: the item fails and only its printer's group
    /// pauses (Q4). The reason is short and carries no path or value (Q12, Q18).
    pub fn copy_failed(&self, item: &QueueItemId, printer: &PrinterId, _reason: &str) {
        let paused = {
            let mut state = self.state.borrow_mut();
            let Ok(index) = Self::index_of(&state, item) else {
                return;
            };
            if &state.items[index].printer != printer {
                return;
            }
            let entry = &mut state.items[index];
            if entry.state != QueueItemState::Running {
                return;
            }
            entry.state = QueueItemState::Failed;
            entry.failure = Some(COPY_FAILED.to_string());
            entry.armed = false;
            if state.paused.contains_key(printer) {
                false
            } else {
                state.paused.insert(printer.clone(), GroupPause::Error);
                true
            }
        };
        self.touch();
        if paused {
            self.emit(QueueEvent::GroupStateChanged {
                printer: printer.clone(),
            });
        }
    }

    /// The queue as text, to keep between page loads. Items that show a secret are never
    /// written (they live in this process only).
    pub fn to_json(&self) -> String {
        let state = self.state.borrow();
        let stored = Stored {
            version: VERSION,
            revision: state.revision,
            next_id: state.next_id,
            items: state
                .items
                .iter()
                .filter(|item| !item.secret)
                .map(|item| StoredItem {
                    id: item.id.clone(),
                    printer: item.printer.0.clone(),
                    title: item.title.clone(),
                    width_um: item.media.width.0,
                    length_um: item.media.length.map(|l| l.0),
                    dpi_x: item.dpi.x,
                    dpi_y: item.dpi.y,
                    copies: item.copies,
                    sent: item.sent,
                    state: match item.state {
                        QueueItemState::Completed => StoredState::Done,
                        QueueItemState::Failed => StoredState::Failed,
                        _ => StoredState::Waiting,
                    },
                    failure: item.failure.clone(),
                    adjust: StoredAdjust {
                        extra_feed_um: item.adjust.extra_feed_um,
                        shift_right_um: item.adjust.shift_right_um,
                        shift_down_um: item.adjust.shift_down_um,
                    },
                    png: item.png.clone(),
                })
                .collect(),
            loaded: state
                .loaded
                .iter()
                .map(|(printer, size)| StoredLoaded {
                    printer: printer.0.clone(),
                    width_um: size.width.0,
                    length_um: size.length.map(|l| l.0),
                })
                .collect(),
        };
        serde_json::to_string(&stored).unwrap_or_default()
    }

    /// Read a stored queue back into this one. On [`QueueLoadError`] the queue is left
    /// unchanged. A queue read back is idle: no item is armed, nothing is sent until a new
    /// confirmed release (Q2).
    pub fn restore(&self, text: &str) -> Result<(), QueueLoadError> {
        if text.trim().is_empty() {
            return Ok(());
        }
        if text.len() > MAX_STORED_BYTES {
            return Err(QueueLoadError::Damaged);
        }
        // The version first, so a v1 value is told apart from a damaged one.
        let probe: VersionProbe =
            serde_json::from_str(text).map_err(|_| QueueLoadError::Damaged)?;
        if probe.version == 1 {
            return Err(QueueLoadError::OldVersion);
        }
        if probe.version != VERSION {
            return Err(QueueLoadError::Damaged);
        }
        let stored: Stored = serde_json::from_str(text).map_err(|_| QueueLoadError::Damaged)?;
        if stored.next_id >= u64::MAX - 1 || stored.items.len() > MAX_JOBS {
            return Err(QueueLoadError::Damaged);
        }
        let mut items = Vec::with_capacity(stored.items.len());
        let mut seen: Vec<&str> = Vec::with_capacity(stored.items.len());
        let mut total = 0usize;
        for stored_item in &stored.items {
            total = total.saturating_add(stored_item.png.len());
            let bad = stored_item.png.is_empty()
                || stored_item.png.len() > MAX_SNAPSHOT_BYTES
                || stored_item.printer.trim().is_empty()
                || stored_item.printer.len() > MAX_PRINTER
                || stored_item.width_um <= 0
                || stored_item.length_um.is_some_and(|l| l <= 0)
                || stored_item.copies < MIN_COPIES
                || stored_item.copies > MAX_COPIES
                || stored_item.sent > stored_item.copies
                || stored_item.id.is_empty()
                || seen.contains(&stored_item.id.as_str())
                || stored_item.dpi_x == 0
                || stored_item.dpi_y == 0;
            if bad {
                return Err(QueueLoadError::Damaged);
            }
            seen.push(stored_item.id.as_str());
            items.push(Item {
                id: stored_item.id.clone(),
                printer: PrinterId(stored_item.printer.clone()),
                title: {
                    let title = clip(&stored_item.title, MAX_NAME);
                    if title.is_empty() {
                        "Label".to_string()
                    } else {
                        title
                    }
                },
                media: MediaSize {
                    width: Um(stored_item.width_um),
                    length: stored_item.length_um.map(Um),
                },
                dpi: Dpi {
                    x: stored_item.dpi_x,
                    y: stored_item.dpi_y,
                },
                adjust: PrintAdjust::new(
                    stored_item.adjust.extra_feed_um,
                    stored_item.adjust.shift_right_um,
                    stored_item.adjust.shift_down_um,
                ),
                copies: stored_item.copies,
                sent: stored_item.sent,
                png: stored_item.png.clone(),
                // A copy that was in flight waits again, a completed item stays done, and a
                // failure keeps its reason (Q2).
                state: match stored_item.state {
                    _ if stored_item.sent == stored_item.copies => QueueItemState::Completed,
                    StoredState::Done => QueueItemState::Completed,
                    StoredState::Failed => QueueItemState::Failed,
                    StoredState::Waiting | StoredState::Printing => QueueItemState::Pending,
                },
                failure: matches!(stored_item.state, StoredState::Failed)
                    .then(|| COPY_FAILED.to_string()),
                secret: false,
                armed: false,
            });
        }
        if total > MAX_TOTAL_BYTES {
            return Err(QueueLoadError::Damaged);
        }
        let mut loaded = BTreeMap::new();
        for entry in stored.loaded.iter().take(MAX_JOBS) {
            if entry.printer.trim().is_empty()
                || entry.printer.len() > MAX_PRINTER
                || entry.width_um <= 0
                || entry.length_um.is_some_and(|l| l <= 0)
            {
                continue;
            }
            loaded.insert(
                PrinterId(entry.printer.clone()),
                MediaSize {
                    width: Um(entry.width_um),
                    length: entry.length_um.map(Um),
                },
            );
        }
        let mut state = self.state.borrow_mut();
        state.items = items;
        state.next_id = stored.next_id;
        // A reload is a visible change even when the list looks the same: a token minted
        // before it must not release after it (Q15). The id counter moved on, and an item that
        // was in flight may have printed, so the person is asked again.
        state.revision = stored.revision.saturating_add(1);
        state.paused.clear();
        state.loaded = loaded;
        state.next_id = state.next_id.max(
            state
                .items
                .iter()
                .filter_map(|i| i.id.strip_prefix('q'))
                .filter_map(|n| n.parse::<u64>().ok())
                .max()
                .unwrap_or(0)
                .saturating_add(1),
        );
        Ok(())
    }
}

/// Which printers a release covers.
#[derive(Clone, Debug)]
enum Scope {
    All,
    Printer(PrinterId),
}

impl Scope {
    fn covers(&self, printer: &PrinterId) -> bool {
        match self {
            Self::All => true,
            Self::Printer(only) => only == printer,
        }
    }
}

/// The printers that have items, in the order they first appear.
fn printers_in_order(items: &[Item]) -> Vec<PrinterId> {
    let mut printers = Vec::new();
    for item in items {
        if !printers.contains(&item.printer) {
            printers.push(item.printer.clone());
        }
    }
    printers
}

/// The groups, from one read of the state (Q3).
fn groups_of(state: &State) -> Vec<QueueGroup> {
    let mut groups: Vec<QueueGroup> = Vec::new();
    for printer in printers_in_order(&state.items) {
        let ids: Vec<QueueItemId> = state
            .items
            .iter()
            .filter(|i| i.printer == printer)
            .map(|i| QueueItemId(i.id.clone()))
            .collect();
        let group = match state.paused.get(&printer) {
            Some(pause) => GroupState::Paused {
                pause: pause.clone(),
            },
            None => {
                let busy = state.items.iter().any(|i| {
                    i.printer == printer
                        && (i.state == QueueItemState::Running
                            || (i.armed && i.state == QueueItemState::Pending))
                });
                if busy {
                    GroupState::Running
                } else {
                    GroupState::Idle
                }
            }
        };
        groups.push(QueueGroup::new(printer, group, ids));
    }
    groups
}

/// Cut `text` to at most `max` characters, trimmed.
fn clip(text: &str, max: usize) -> String {
    text.trim().chars().take(max).collect()
}

// ---- the stored form (version 2) ----------------------------------------------------------

/// Just enough of a stored value to tell a v1 queue from a damaged one.
#[derive(Deserialize)]
struct VersionProbe {
    version: u32,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    version: u32,
    #[serde(default)]
    revision: u64,
    #[serde(default = "first_id")]
    next_id: u64,
    #[serde(default)]
    items: Vec<StoredItem>,
    #[serde(default)]
    loaded: Vec<StoredLoaded>,
}

fn first_id() -> u64 {
    1
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredItem {
    id: String,
    printer: String,
    #[serde(default)]
    title: String,
    width_um: i32,
    length_um: Option<i32>,
    dpi_x: u16,
    dpi_y: u16,
    copies: u32,
    #[serde(default)]
    sent: u32,
    #[serde(default)]
    state: StoredState,
    #[serde(default)]
    failure: Option<String>,
    #[serde(default)]
    adjust: StoredAdjust,
    #[serde(with = "base64_bytes")]
    png: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum StoredState {
    #[default]
    Waiting,
    Printing,
    Done,
    Failed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredAdjust {
    #[serde(default)]
    extra_feed_um: i32,
    #[serde(default)]
    shift_right_um: i32,
    #[serde(default)]
    shift_down_um: i32,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredLoaded {
    printer: String,
    width_um: i32,
    length_um: Option<i32>,
}

/// PNG bytes as base64 text in the stored queue.
mod base64_bytes {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<u8>, D::Error> {
        let text = String::deserialize(deserializer)?;
        // Refuse before decoding: the text is a third longer than the bytes.
        if text.len() > super::MAX_SNAPSHOT_BYTES / 3 * 4 + 4 {
            return Err(serde::de::Error::custom("the picture is too large"));
        }
        STANDARD.decode(text).map_err(serde::de::Error::custom)
    }
}

// ---- the contract -------------------------------------------------------------------------

#[async_trait::async_trait(?Send)]
impl PrintQueueContract for WebQueue {
    fn capabilities(&self) -> QueueCapabilities {
        WebQueue::capabilities(self)
    }

    async fn add_picture(&self, job: PictureJob) -> Result<QueueItemId, QueueError> {
        WebQueue::add_picture(self, job)
    }

    async fn list(&self) -> Result<Vec<QueueItem>, QueueError> {
        WebQueue::list(self)
    }

    async fn groups(&self) -> Result<Vec<QueueGroup>, QueueError> {
        WebQueue::groups(self)
    }

    async fn totals(&self) -> Result<QueueTotals, QueueError> {
        WebQueue::totals(self)
    }

    async fn move_item(
        &self,
        item: &QueueItemId,
        before: Option<&QueueItemId>,
    ) -> Result<(), QueueError> {
        WebQueue::move_item(self, item, before)
    }

    async fn set_copies(
        &self,
        item: &QueueItemId,
        copies: u32,
    ) -> Result<CopiesChange, QueueError> {
        WebQueue::set_copies(self, item, copies)
    }

    async fn remove(&self, item: &QueueItemId) -> Result<(), QueueError> {
        WebQueue::remove(self, item)
    }

    async fn clear(&self) -> Result<(), QueueError> {
        WebQueue::clear(self)
    }

    async fn clear_done(&self) -> Result<(), QueueError> {
        WebQueue::clear_done(self)
    }

    async fn pause_all(&self) -> Result<(), QueueError> {
        WebQueue::pause_all(self)
    }

    async fn pause_group(&self, printer: &PrinterId) -> Result<(), QueueError> {
        WebQueue::pause_group(self, printer)
    }

    async fn resume_item(&self, item: &QueueItemId) -> Result<(), QueueError> {
        WebQueue::resume_item(self, item)
    }

    async fn print_all(
        &self,
        scope: PrintScope,
        confirmation: ConfirmationToken,
    ) -> Result<ReleaseOutcome, QueueError> {
        WebQueue::print_all(self, scope, confirmation)
    }

    async fn continue_group(
        &self,
        printer: &PrinterId,
        confirmation: ConfirmationToken,
    ) -> Result<ReleaseOutcome, QueueError> {
        WebQueue::continue_group(self, printer, confirmation)
    }

    async fn note_loaded(&self, printer: &PrinterId, size: MediaSize) -> Result<(), QueueError> {
        WebQueue::note_loaded(self, printer, size)
    }

    fn events(&self) -> QueueEvents {
        self.events.subscribe()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use bytes::Bytes;

    fn size(width_mm: i32, length_mm: i32) -> MediaSize {
        MediaSize {
            width: Um::from_mm(width_mm),
            length: Some(Um::from_mm(length_mm)),
        }
    }

    fn picture(printer: &str, copies: u32) -> PictureJob {
        PictureJob::new(
            Bytes::from_static(b"\x89PNG\r\n\x1a\n"),
            size(50, 30),
            Dpi { x: 203, y: 203 },
            copies,
            "Shelf label",
            PrinterId(printer.to_string()),
        )
        .with_contains_secrets(false)
    }

    fn token(queue: &WebQueue) -> ConfirmationToken {
        ConfirmationToken::new(queue.revision())
    }

    #[test]
    fn a_new_queue_is_empty_and_idle() {
        let queue = WebQueue::new();
        assert!(queue.list().unwrap().is_empty());
        assert!(queue.groups().unwrap().is_empty());
        let totals = queue.totals().unwrap();
        assert_eq!(totals.items, 0);
        assert_eq!(totals.revision, QueueRevision(0));
        assert_eq!(queue.capabilities().missing().len(), 6);
    }

    #[test]
    fn adding_keeps_a_picture_without_arming_it() {
        let queue = WebQueue::new();
        let id = queue.add_picture(picture("usb:1", 2)).unwrap();
        let item = &queue.list().unwrap()[0];
        assert_eq!(item.id, id);
        assert_eq!(item.copies, 2);
        assert_eq!(item.state, QueueItemState::Pending);
        assert_eq!(queue.next_copy(), WebStep::Stop);
        let groups = queue.groups().unwrap();
        assert_eq!(groups[0].state, GroupState::Idle);
        assert_eq!(groups[0].items, [id]);
    }

    #[test]
    fn limits_are_refused_before_anything_changes() {
        let queue = WebQueue::new();
        let before = queue.revision();
        assert!(matches!(
            queue.add_picture(picture("usb:1", 0)),
            Err(QueueError::TooLarge {
                limit: QueueLimit::Copies
            })
        ));
        assert!(matches!(
            queue.add_picture(picture("usb:1", 100)),
            Err(QueueError::TooLarge {
                limit: QueueLimit::Copies
            })
        ));
        assert_eq!(queue.revision(), before);
        assert!(queue.list().unwrap().is_empty());
    }

    #[test]
    fn a_secret_picture_is_never_stored() {
        let queue = WebQueue::new();
        let mut secret = picture("usb:1", 1);
        secret.contains_secrets = true;
        queue.add_picture(secret).unwrap();
        queue.add_picture(picture("usb:1", 1)).unwrap();
        let text = queue.to_json();
        assert_eq!(queue.list().unwrap().len(), 2);
        let restored = WebQueue::new();
        restored.restore(&text).unwrap();
        assert_eq!(
            restored.list().unwrap().len(),
            1,
            "only the kept picture came back"
        );
        assert!(!restored.list().unwrap()[0].secret);
    }

    #[test]
    fn arming_a_release_raises_the_revision_and_shows_the_group_running() {
        let queue = WebQueue::new();
        queue.add_picture(picture("usb:1", 1)).unwrap();
        let before = queue.revision();
        queue.print_all(PrintScope::All, token(&queue)).unwrap();
        assert!(
            queue.revision() > before,
            "arming is visible as a Running group (Q15)"
        );
        assert_eq!(queue.groups().unwrap()[0].state, GroupState::Running);
        let printer = PrinterId("usb:1".to_string());
        assert_eq!(
            queue
                .continue_group(&printer, ConfirmationToken::new(before))
                .unwrap(),
            ReleaseOutcome::Changed,
            "a token from before the release is stale"
        );
    }

    #[test]
    fn a_reload_bumps_the_revision_and_an_old_token_changes_nothing() {
        let queue = WebQueue::new();
        queue.add_picture(picture("usb:1", 1)).unwrap();
        let before = ConfirmationToken::new(queue.revision());
        let text = queue.to_json();
        let restored = WebQueue::new();
        restored.restore(&text).unwrap();
        assert!(
            restored.revision() > before.revision,
            "a reload is visible (Q15)"
        );
        let printer = PrinterId("usb:1".to_string());
        assert_eq!(
            restored.continue_group(&printer, before).unwrap(),
            ReleaseOutcome::Changed
        );
        assert_eq!(restored.next_copy(), WebStep::Stop, "a reload is idle (Q2)");
    }

    #[test]
    fn clear_done_forgets_a_stale_pause_and_roll_note() {
        let queue = WebQueue::new();
        let printer = PrinterId("usb:1".to_string());
        queue.note_loaded(&printer, size(50, 30)).unwrap();
        queue.add_picture(picture("usb:1", 1)).unwrap();
        queue.print_all(PrintScope::All, token(&queue)).unwrap();
        match queue.next_copy() {
            WebStep::Send(copy) => queue.copy_sent(&copy.item, &copy.printer),
            WebStep::Stop => panic!("the released item must be sendable"),
        }
        queue.pause_group(&printer).unwrap();
        queue.clear_done().unwrap();
        assert!(queue.list().unwrap().is_empty());
        {
            let state = queue.state.borrow();
            assert!(!state.paused.contains_key(&printer));
            assert!(!state.loaded.contains_key(&printer));
        }
        // A new item on that printer is not left paused and starts on its own release.
        queue.add_picture(picture("usb:1", 1)).unwrap();
        queue.print_all(PrintScope::All, token(&queue)).unwrap();
        assert!(
            matches!(queue.next_copy(), WebStep::Send(_)),
            "an emptied printer must not stay paused"
        );
    }

    #[test]
    fn an_awaited_event_stream_is_woken_by_an_emit() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::task::{Context, Wake, Waker};

        struct Flag(AtomicBool);
        impl Wake for Flag {
            fn wake(self: Arc<Self>) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let queue = WebQueue::new();
        let mut stream = queue.events();
        let flag = Arc::new(Flag(AtomicBool::new(false)));
        let waker = Waker::from(Arc::clone(&flag));
        let mut cx = Context::from_waker(&waker);
        assert!(
            futures_core::Stream::poll_next(stream.as_mut(), &mut cx).is_pending(),
            "a quiet queue keeps the subscriber waiting"
        );
        let before = flag.0.load(Ordering::SeqCst);
        assert!(!before);
        queue.add_picture(picture("usb:1", 1)).unwrap();
        assert!(
            flag.0.load(Ordering::SeqCst),
            "emit did not wake the waiting subscriber"
        );
        let event = futures_core::Stream::poll_next(stream.as_mut(), &mut cx);
        assert!(matches!(
            event,
            Poll::Ready(Some(QueueEvent::QueueChanged { .. }))
        ));
    }

    #[test]
    fn the_stored_round_trip_is_v2_and_idle() {
        let queue = WebQueue::new();
        let a = queue.add_picture(picture("usb:1", 2)).unwrap();
        queue.print_all(PrintScope::All, token(&queue)).unwrap();
        // Send one copy, then store while the item waits for the next.
        match queue.next_copy() {
            WebStep::Send(copy) => queue.copy_sent(&copy.item, &copy.printer),
            WebStep::Stop => panic!("the released item must be sendable"),
        }
        let text = queue.to_json();
        assert!(text.contains("\"version\":2"));
        let restored = WebQueue::new();
        restored.restore(&text).unwrap();
        let item = &restored.list().unwrap()[0];
        assert_eq!(item.id, a);
        assert_eq!(item.state, QueueItemState::Pending);
        assert_eq!(item.shares[0].sent, 1);
        assert_eq!(restored.next_copy(), WebStep::Stop, "a reload is idle");
        assert!(
            restored
                .groups()
                .unwrap()
                .iter()
                .all(|g| g.state == GroupState::Idle)
        );
    }

    #[test]
    fn a_v1_value_is_told_apart_from_a_damaged_one() {
        let queue = WebQueue::new();
        assert_eq!(
            queue.restore("{\"version\":1,\"nextId\":1,\"jobs\":[]}"),
            Err(QueueLoadError::OldVersion)
        );
        assert_eq!(
            queue.restore("{\"version\":3,\"nextId\":1,\"items\":[]}"),
            Err(QueueLoadError::Damaged)
        );
        assert_eq!(queue.restore("not json"), Err(QueueLoadError::Damaged));
        assert!(queue.list().unwrap().is_empty());
    }

    #[test]
    fn an_over_limit_stored_queue_is_refused() {
        let queue = WebQueue::new();
        let too_long = format!(
            "{{\"version\":2,\"items\":[],\"pad\":\"{}\"}}",
            "x".repeat(MAX_STORED_BYTES)
        );
        assert_eq!(queue.restore(&too_long), Err(QueueLoadError::Damaged));
    }

    #[test]
    fn a_failure_reason_is_short_and_has_no_path() {
        let queue = WebQueue::new();
        queue.add_picture(picture("usb:1", 2)).unwrap();
        queue.print_all(PrintScope::All, token(&queue)).unwrap();
        let copy = match queue.next_copy() {
            WebStep::Send(copy) => copy,
            WebStep::Stop => panic!("released"),
        };
        let long = format!(
            "cannot write /var/tmp/{}/label.png\n{}",
            "x".repeat(200),
            "y".repeat(200)
        );
        queue.copy_failed(&copy.item, &copy.printer, &long);
        let reason = queue.list().unwrap()[0].failure.clone().unwrap();
        assert!(reason.len() <= 120, "{reason}");
        assert!(!reason.contains('/') && !reason.contains('\\'));
        assert!(!reason.contains('\n'));
        assert_eq!(
            queue.groups().unwrap()[0].state,
            GroupState::Paused {
                pause: GroupPause::Error
            }
        );
    }

    #[test]
    fn words_for_counts_and_sizes() {
        assert_eq!(copies_text(1), "1 copy");
        assert_eq!(copies_text(4), "4 copies");
        assert_eq!(size_text(100_000, Some(150_000)), "100 × 150 mm");
        assert_eq!(size_text(62_000, None), "62 mm wide, continuous");
        assert_eq!(size_text(50_800, Some(25_400)), "50.8 × 25.4 mm");
    }

    #[test]
    fn the_capabilities_name_every_missing_feature() {
        let queue = WebQueue::new();
        assert_eq!(
            queue.capabilities().missing(),
            [
                "labels",
                "packs",
                "batches",
                "secret_items",
                "counters",
                "confirm_native"
            ]
        );
        let caps = queue.capabilities();
        assert!(caps.pictures && caps.per_printer_pause && caps.roll_change && caps.crash_recovery);
    }

    #[test]
    fn refused_moves_preserve_the_source_and_revision() {
        let queue = WebQueue::new();
        let item = queue.add_picture(picture("usb:1", 1)).unwrap();
        let revision = queue.revision();
        let unknown = QueueItemId("missing".into());
        for before in [&item, &unknown] {
            assert!(queue.move_item(&item, Some(before)).is_err());
            assert_eq!(queue.revision(), revision);
            assert_eq!(queue.list().unwrap()[0].id, item);
        }
    }

    #[test]
    fn editing_armed_copies_requires_confirmation_before_later_items_send() {
        let queue = WebQueue::new();
        let first = queue.add_picture(picture("usb:1", 1)).unwrap();
        queue.add_picture(picture("usb:1", 1)).unwrap();
        queue.print_all(PrintScope::All, token(&queue)).unwrap();

        queue.set_copies(&first, 2).unwrap();
        assert_eq!(queue.next_copy(), WebStep::Stop);
        queue.print_all(PrintScope::All, token(&queue)).unwrap();
        assert!(matches!(queue.next_copy(), WebStep::Send(copy) if copy.item == first));
    }

    #[test]
    fn a_copy_report_for_an_unknown_item_changes_nothing() {
        let queue = WebQueue::new();
        let unknown = QueueItemId("q99".to_string());
        let printer = PrinterId("usb:1".to_string());
        let before = queue.revision();
        queue.copy_sent(&unknown, &printer);
        queue.copy_failed(&unknown, &printer, "x");
        assert_eq!(queue.revision(), before);
        assert!(queue.list().unwrap().is_empty());
    }
}
