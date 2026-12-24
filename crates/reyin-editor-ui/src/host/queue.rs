//! The print queue of batches and packs in the host: the list, the printers' groups, and
//! the calls that change or release the queue.
//!
//! * **The page names nothing.** An item and a printer are numbers this file (and the preview's
//!   printer table) issue for this session and never reuse; the engine's item id and printer id
//!   never reach the page, and a number the page makes up is "not found".
//! * **Reading.** Everything shown is read from the engine's queue (`QueueHost::read`) and turned
//!   into views: titles and printer names are [`display_text`], a roll size is built from numbers,
//!   and a state the engine adds later is shown as a held printer or a paused item (nothing prints).
//! * **Releasing** (Print all, Continue, Print this printer). Three buttons send labels through
//!   two calls, so each asks the person in a window of the operating system
//!   ([`ConfirmKind::PrintQueue`], [`ConfirmKind::ContinueQueueGroup`]):
//!   1. the host reads the queue **before** the window and builds the operation: the scope (every
//!      printer, or one) as its target, the queue revision of that read, and a SHA-256 over the
//!      ordered items of the scope with their prints and states (and, for Continue, the printer's
//!      hold) as its digest, so a window can only be spent on exactly what it stated;
//!   2. the window states the numbers of that read;
//!   3. only [`origin::print_queue`] / [`origin::continue_queue_group`] release, and they mint the
//!      contract's `ConfirmationToken` from the answer (the revision the person was shown). The
//!      owner compares that revision with its own under one lock (Q1, Q15): if the queue changed
//!      since, nothing is released and the answer is [`QueueRelease::Changed`].
//! * **Not confirmed** (no label leaves for a printer): move, remove, Clear, Clear done, Pause,
//!   pause one printer, change copies and retry a failed **picture** (a failed run is retried in
//!   its own panel and released by Continue, never here). They are listed in
//!   `UNCONFIRMED_QUEUE_CALLS` and quoted in the pull request (BA-23).
//! * A key for a pack that asks for one (`confirm_secret_transport`, `supply_secret`) is not here: such an item
//!   shows "Waiting for a key" and cannot be opened.

use super::confirm::{ConfirmKind, ConfirmPort, ConfirmSummary, Operation};
use super::engine::{Engine, Running};
use super::origin::{self, ReleaseError};
use super::pack::PackHost;
use super::preview::{Printers, map_core_error};
use reyin::batch::BatchId;
use reyin::batch::queue::{
    GroupPause, GroupState, ItemId, ItemState, PartFate, PrintScope, QueueGroup, QueueItem,
    QueueKind, ReleaseOutcome,
};
use reyin_editor_core::queue::size_text;
use reyin_editor_core::screens::batch::run_step::needs_large_confirmation;
use reyin_editor_core::screens::pack::api::PackRunRef;
use reyin_editor_core::screens::queue::{
    GroupEntry, GroupStateView, GroupView, ItemStateView, PictureRequest, PrintScopeView,
    QueueItemRef, QueueItemView, QueueKindView, QueueRelease, QueueTotals, QueueView, ShareView,
};
use reyin_editor_core::screens::{
    ApiError, ApiErrorKind, Cursor, DisplayText, Page, PageRequest, PrinterChoice, display_text,
};
use reyin_model::ids::PrinterId;
use reyin_model::queue::{QueueError, QueueRevision};
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

fn unavailable() -> ApiError {
    ApiError::new(ApiErrorKind::Unavailable)
}

fn not_found() -> ApiError {
    ApiError::new(ApiErrorKind::NotFound)
}

fn refused(code: &'static str) -> ApiError {
    ApiError::new(ApiErrorKind::Refused).with_code(code)
}

/// The most items a read of the queue gives back (the engine's limit).
const READ_CAP: usize = 500;

/// What one read of the engine's queue gave: plain data. The revision is read **before** the items
/// and groups, so a change in between is never released unseen: the revision the person is shown
/// is older than the state, and the owner refuses the token ([`QueueRelease::Changed`]).
struct Read {
    revision: QueueRevision,
    items: Vec<QueueItem>,
    groups: Vec<QueueGroup>,
    names: Vec<(PrinterId, String)>,
    links: Vec<(PrinterId, reyin_model::transport::TransportKind)>,
}

/// The label size a single print sent while the engine was not running. The queue has no group to
/// note it on yet, so the host keeps it and notes it when the engine starts: otherwise the first
/// queued item of another size would never ask about the roll.
#[derive(Clone, Debug)]
struct LoadedNote {
    printer: String,
    width_um: i32,
    length_um: i32,
}

/// The queue side of the host.
pub struct QueueHost {
    engine: Rc<Engine>,
    /// The engine's item ids by the number the page was given.
    items: RefCell<BTreeMap<u64, ItemId>>,
    next: Cell<u64>,
    /// The last single print whose size the engine did not know yet (it was not running). Noted
    /// once when the engine next starts, then dropped.
    pending_loaded: RefCell<Option<LoadedNote>>,
    /// A release or continue is running: a single print must not start until it returns, even
    /// before the first item reaches `Running`.
    releasing: Cell<bool>,
}

impl QueueHost {
    /// The queue side on `engine`.
    #[must_use]
    pub fn new(engine: Rc<Engine>) -> Self {
        Self {
            engine,
            items: RefCell::new(BTreeMap::new()),
            next: Cell::new(1),
            pending_loaded: RefCell::new(None),
            releasing: Cell::new(false),
        }
    }

    fn number_of(&self, id: &ItemId) -> u64 {
        let mut items = self.items.borrow_mut();
        if let Some((n, _)) = items.iter().find(|(_, v)| *v == id) {
            return *n;
        }
        let n = self.next.get();
        self.next.set(n + 1);
        items.insert(n, id.clone());
        n
    }

    fn item_id(&self, item: QueueItemRef) -> Result<ItemId, ApiError> {
        self.items
            .borrow()
            .get(&item.id())
            .cloned()
            .ok_or_else(not_found)
    }

    /// Read the queue and the printers' names. The drawer builds the engine (it recovers the
    /// journal's items, paused), as does the toolbar's first count (`queue_len` of the pack host).
    async fn read(&self) -> Result<Option<Read>, ApiError> {
        if !self.engine.is_running() && self.engine.data_dir().is_none() {
            return Ok(None);
        }
        let running = self.engine.get().await?;
        // A single print before the first queue use left its size behind: the queue's roll question
        // starts from it, as if the engine had been up at that print.
        self.apply_pending_loaded(&running).await;
        let read = tokio::task::spawn_blocking(move || {
            let packs = running.packs()?;
            // The revision first: a change after it, before the list below, is refused by the
            // owner rather than released unseen.
            let revision = packs.queue_revision().map_err(|e| queue_error(&e))?;
            let items = packs.queue_list().map_err(|e| map_core_error(&e))?;
            let groups = packs.queue_groups().map_err(|e| map_core_error(&e))?;
            let names = running
                .manager()
                .printers()
                .map(|all| all.into_iter().map(|p| (p.id, p.name)).collect())
                .unwrap_or_default();
            let links = running
                .manager()
                .printers()
                .map(|all| all.into_iter().map(|p| (p.id, p.address.kind)).collect())
                .unwrap_or_default();
            Ok::<_, ApiError>(Read {
                revision,
                items,
                groups,
                names,
                links,
            })
        })
        .await
        .map_err(|_| unavailable())??;
        Ok(Some(read))
    }

    /// The queue as views, from one read.
    fn views(
        &self,
        read: &Read,
        printers: &RefCell<Printers>,
    ) -> (Vec<QueueItemView>, Vec<GroupView>) {
        let mut table = printers.borrow_mut();
        let mut choice_of = |id: &PrinterId| -> (PrinterChoice, DisplayText) {
            let known = read.names.iter().find(|(p, _)| p == id).map(|(_, n)| n);
            let name = known.cloned().unwrap_or_else(|| "Printer".to_owned());
            let link = read.links.iter().find(|(p, _)| p == id).map(|(_, k)| *k);
            let number = table.number_of(id.clone(), name.clone(), link);
            (PrinterChoice::issue(number), display_text(&name, 80))
        };
        let number_in_queue = |id: &ItemId| -> u32 {
            read.items
                .iter()
                .position(|i| &i.id == id)
                .map_or(0, |p| u32::try_from(p + 1).unwrap_or(u32::MAX))
        };
        let items: Vec<QueueItemView> = read
            .items
            .iter()
            .take(READ_CAP)
            .enumerate()
            .map(|(at, it)| QueueItemView {
                item: QueueItemRef::issue(self.number_of(&it.id)),
                number: u32::try_from(at + 1).unwrap_or(u32::MAX),
                kind: kind_view(it.kind),
                title: display_text(&it.title, 80),
                copies: it.copies,
                sent: u32::try_from(it.sent).unwrap_or(u32::MAX),
                prints: it.prints,
                shares: it
                    .shares
                    .iter()
                    .map(|s| {
                        let (printer, printer_name) = choice_of(&s.printer);
                        ShareView {
                            printer,
                            printer_name,
                            prints: s.prints,
                            sent: u32::try_from(s.sent).unwrap_or(u32::MAX),
                            state: state_view(s.state),
                        }
                    })
                    .collect(),
                state: state_view(it.state),
                counter_when_printing: it.counter_note.is_some()
                    && !matches!(it.kind, QueueKind::Label | QueueKind::Picture),
                secret_present: it.secret,
                failure: it
                    .failure
                    .as_deref()
                    .map(|reason| display_text(reason, 200)),
                kept_by_clear: kept_by_clear(it),
            })
            .collect();
        let groups = read
            .groups
            .iter()
            .map(|g| {
                let (printer, name) = choice_of(&g.printer);
                GroupView {
                    printer,
                    name,
                    state: match holder_of(&g.printer, &read.items) {
                        Some(item) => GroupStateView::HeldByItem {
                            item_number: number_in_queue(&item.id),
                        },
                        None => group_view(&g.state, &number_in_queue),
                    },
                    entries: g
                        .items
                        .iter()
                        .map(|(id, share)| {
                            let whole = read.items.iter().find(|i| &i.id == id);
                            GroupEntry {
                                item: QueueItemRef::issue(self.number_of(id)),
                                number: number_in_queue(id),
                                kind: whole.map_or(QueueKindView::Label, |i| kind_view(i.kind)),
                                title: whole
                                    .map(|i| display_text(&i.title, 80))
                                    .unwrap_or_default(),
                                copies: whole.map_or(share.prints as u32, |i| i.copies),
                                sent: u32::try_from(share.sent).unwrap_or(u32::MAX),
                                prints: share.prints,
                                state: state_view(share.state),
                                counter_when_printing: whole.is_some_and(|i| {
                                    i.counter_note.is_some()
                                        && !matches!(i.kind, QueueKind::Label | QueueKind::Picture)
                                }),
                                secret_present: whole.is_some_and(|i| i.secret),
                                failure: whole
                                    .and_then(|i| i.failure.as_deref())
                                    .map(|reason| display_text(reason, 200)),
                                kept_by_clear: whole.is_some_and(kept_by_clear),
                            }
                        })
                        .collect(),
                }
            })
            .collect();
        (items, groups)
    }

    /// A page of the items.
    pub(super) async fn list(
        &self,
        from: u64,
        page: PageRequest,
        packs: &PackHost,
        printers: &RefCell<Printers>,
    ) -> Result<Page<QueueItemView>, ApiError> {
        let Some(read) = self.read().await? else {
            return Ok(Page::new(Vec::new(), page, None, Some(0)));
        };
        packs.note_queue_len(read.items.len());
        let (items, _) = self.views(&read, printers);
        let total = items.len() as u64;
        let start = usize::try_from(from).unwrap_or(usize::MAX).min(items.len());
        let end = start.saturating_add(page.limit() as usize).min(items.len());
        let next = (end < items.len()).then(|| Cursor::new(end.to_string()));
        Ok(Page::new(
            items[start..end].to_vec(),
            page,
            next,
            Some(total),
        ))
    }

    /// The first page of the items, the groups and the totals from one read of the engine.
    pub(super) async fn view(
        &self,
        page: PageRequest,
        packs: &PackHost,
        printers: &RefCell<Printers>,
    ) -> Result<QueueView, ApiError> {
        let Some(read) = self.read().await? else {
            return Ok(QueueView::default());
        };
        packs.note_queue_len(read.items.len());
        let (items, groups) = self.views(&read, printers);
        let totals = Self::totals_of(&items, &groups);
        let end = items.len().min(page.limit() as usize);
        Ok(QueueView {
            more: end < items.len(),
            items: items[..end].to_vec(),
            groups,
            totals,
        })
    }

    fn totals_of(items: &[QueueItemView], groups: &[GroupView]) -> QueueTotals {
        QueueTotals {
            items: u32::try_from(items.iter().filter(|i| !i.state.ended()).count())
                .unwrap_or(u32::MAX),
            pending_prints: groups.iter().map(GroupView::pending_prints).sum(),
            movable: u32::try_from(items.iter().filter(|i| i.movable()).count())
                .unwrap_or(u32::MAX),
            done: u32::try_from(
                items
                    .iter()
                    .filter(|i| i.state == ItemStateView::Done)
                    .count(),
            )
            .unwrap_or(u32::MAX),
        }
    }

    /// The printers' groups.
    pub(super) async fn groups(
        &self,
        packs: &PackHost,
        printers: &RefCell<Printers>,
    ) -> Result<Vec<GroupView>, ApiError> {
        let Some(read) = self.read().await? else {
            return Ok(Vec::new());
        };
        packs.note_queue_len(read.items.len());
        Ok(self.views(&read, printers).1)
    }

    /// What the queue holds.
    pub(super) async fn totals(
        &self,
        packs: &PackHost,
        printers: &RefCell<Printers>,
    ) -> Result<QueueTotals, ApiError> {
        let Some(read) = self.read().await? else {
            return Ok(QueueTotals::default());
        };
        packs.note_queue_len(read.items.len());
        let (items, groups) = self.views(&read, printers);
        Ok(Self::totals_of(&items, &groups))
    }

    /// Run `call` on the queue off the UI thread.
    async fn on_queue<T: Send + 'static>(
        &self,
        call: impl FnOnce(&reyin::blocking::BlockingPackService) -> Result<T, reyin::Error>
        + Send
        + 'static,
    ) -> Result<T, ApiError> {
        let running = self.engine.get().await?;
        self.apply_pending_loaded(&running).await;
        tokio::task::spawn_blocking(move || {
            let packs = running.packs()?;
            call(&packs).map_err(|e| map_core_error(&e))
        })
        .await
        .map_err(|_| unavailable())?
    }

    /// Run a queue-contract call off the UI thread; its errors are the contract's.
    async fn on_queue_contract<T: Send + 'static>(
        &self,
        call: impl FnOnce(&reyin::blocking::BlockingPackService) -> Result<T, QueueError>
        + Send
        + 'static,
    ) -> Result<T, ApiError> {
        let running = self.engine.get().await?;
        self.apply_pending_loaded(&running).await;
        tokio::task::spawn_blocking(move || {
            let packs = running.packs()?;
            call(&packs).map_err(|e| queue_error(&e))
        })
        .await
        .map_err(|_| unavailable())?
    }

    /// Note the size of a single print the engine was not up for, once it is. Best effort: a note
    /// that cannot be applied changes nothing (the queue asks about the roll again), and it is
    /// not retried, so one dead printer cannot fail every read.
    async fn apply_pending_loaded(&self, running: &Arc<Running>) {
        let Some(note) = self.pending_loaded.borrow_mut().take() else {
            return;
        };
        let Some((address, profile)) = known_printer(&note.printer) else {
            return;
        };
        let running = Arc::clone(running);
        let noted = tokio::task::spawn_blocking(move || {
            let printer = running.manager().add_manual(address, &profile).ok()?;
            let packs = running.packs().ok()?;
            let size = reyin_model::media::MediaSize {
                width: reyin_model::units::Um(note.width_um),
                length: (note.length_um > 0).then_some(reyin_model::units::Um(note.length_um)),
            };
            packs.queue_note_loaded(&printer.id, size).ok()
        })
        .await;
        let _ = noted;
    }

    /// Keep a rendered label for later (the Print screen's "Add to queue"): one picture item on
    /// the printer the Print screen chose. Nothing prints. A label with a Secret field is
    /// memory-only (`contains_secrets`); any other is stored in the data folder's picture store
    /// and comes back after a restart as pending (a restart is never a resume).
    pub(super) async fn add_picture(&self, req: PictureRequest) -> Result<QueueItemRef, ApiError> {
        // The queue's long-lived engine registers no Bluetooth provider (no permission prompt
        // from a background service), so a Bluetooth item would be stored and then never sent.
        // Refuse it here, before anything is kept, and leave that printer to the Print screen.
        if queue_refuses_bluetooth(&req.printer) {
            return Err(refused("printer_bluetooth_unsupported"));
        }
        let Some((address, profile)) = known_printer(&req.printer) else {
            return Err(refused("printer_unknown"));
        };
        if profile.trim().is_empty() {
            // A printer that was found but not identified has no profile in its choice: the
            // person has to set it up before its labels can be queued.
            return Err(refused("printer_needs_setup"));
        }
        let dpi = u16::try_from(req.dpi)
            .ok()
            .filter(|d| *d > 0)
            .ok_or_else(|| refused("invalid_picture"))?;
        if req.width_um <= 0 || req.length_um < 0 || req.copies == 0 {
            return Err(refused("invalid_picture"));
        }
        let running = self.engine.get().await?;
        // The roll question must start from the size a single print really sent, even when that
        // print came before this engine was built.
        self.apply_pending_loaded(&running).await;
        let id = tokio::task::spawn_blocking(move || {
            let printer = running
                .manager()
                .add_manual(address, &profile)
                .map_err(|e| map_core_error(&e))?;
            let packs = running.packs()?;
            let job = reyin_model::queue::PictureJob::new(
                req.png.into(),
                reyin_model::media::MediaSize {
                    width: reyin_model::units::Um(req.width_um),
                    length: (req.length_um > 0).then_some(reyin_model::units::Um(req.length_um)),
                },
                reyin_model::units::Dpi::square(dpi),
                req.copies,
                req.title,
                printer.id,
            )
            .with_adjust(req.adjust)
            .with_contains_secrets(req.secret_present);
            packs.queue_add_picture(job).map_err(|e| queue_error(&e))
        })
        .await
        .map_err(|_| unavailable())??;
        Ok(QueueItemRef::issue(self.number_of(&ItemId::from(id))))
    }

    /// The Print screen printed a label of this size on this printer. The size is noted at once
    /// while the engine runs; before the first queue use the host keeps it and notes it when the
    /// engine starts, so the first queued item of another size still asks about the roll.
    pub(super) async fn note_loaded(
        &self,
        printer: String,
        width_um: i32,
        length_um: i32,
    ) -> Result<(), ApiError> {
        if width_um <= 0 || known_printer(&printer).is_none() {
            return Ok(());
        }
        *self.pending_loaded.borrow_mut() = Some(LoadedNote {
            printer,
            width_um,
            length_um,
        });
        if self.engine.is_running() {
            let running = self.engine.get().await?;
            self.apply_pending_loaded(&running).await;
        }
        Ok(())
    }

    /// Whether the queue is sending now: a release or continue is in flight, or an item or share
    /// is printing. Never starts the engine.
    pub(super) async fn sending(&self) -> Result<bool, ApiError> {
        if self.releasing.get() {
            return Ok(true);
        }
        // Reading a stopped queue would build its engine. A queue that is not running is not
        // sending, so the toolbar and the Print screen can ask this without starting anything.
        if !self.engine.is_running() {
            return Ok(false);
        }
        let Some(read) = self.read().await? else {
            return Ok(false);
        };
        Ok(queue_is_sending(&read.items))
    }

    /// Move an item before another, or to the end.
    pub(super) async fn move_item(
        &self,
        item: QueueItemRef,
        before: Option<QueueItemRef>,
    ) -> Result<(), ApiError> {
        let item = self.item_id(item)?;
        let before = before.map(|b| self.item_id(b)).transpose()?;
        self.on_queue(move |s| s.queue_move(&item, before.as_ref()))
            .await
            .map_err(|_| refused("not_moved"))
    }

    /// Take an item out.
    pub(super) async fn remove(&self, item: QueueItemRef) -> Result<(), ApiError> {
        let item = self.item_id(item)?;
        self.on_queue(move |s| s.queue_remove(&item))
            .await
            .map_err(|_| refused("not_removed"))
    }

    /// Take out every item that has not started.
    pub(super) async fn clear(&self) -> Result<(), ApiError> {
        self.on_queue(|s| s.queue_clear())
            .await
            .map_err(|_| refused("not_removed"))
    }

    /// Hold every printer.
    pub(super) async fn pause(&self) -> Result<(), ApiError> {
        self.on_queue(|s| s.queue_pause_all()).await
    }

    /// Hold one printer: its copy in flight finishes, nothing more is sent to it.
    pub(super) async fn pause_group(
        &self,
        printer: PrinterChoice,
        printers: &RefCell<Printers>,
    ) -> Result<(), ApiError> {
        let id = printer_id(printer, printers)?;
        self.on_queue_contract(move |s| s.queue_pause_group(&id))
            .await
    }

    /// Take out every item that has ended.
    pub(super) async fn clear_done(&self) -> Result<(), ApiError> {
        self.on_queue_contract(|s| s.queue_clear_done()).await
    }

    /// Change the copies of a label or picture item. Answers whether the template's counter now
    /// shows a gap.
    pub(super) async fn set_copies(
        &self,
        item: QueueItemRef,
        copies: u32,
    ) -> Result<bool, ApiError> {
        let id = reyin_model::queue::QueueItemId::from(self.item_id(item)?);
        self.on_queue_contract(move |s| s.queue_set_copies(&id, copies))
            .await
            .map(|change| change.counter_gap)
    }

    /// Make a failed item wait again, keeping the copies already sent. Nothing is sent until a
    /// confirmed Print all or Continue of its printer.
    pub(super) async fn resume_item(&self, item: QueueItemRef) -> Result<(), ApiError> {
        let id = reyin_model::queue::QueueItemId::from(self.item_id(item)?);
        self.on_queue_contract(move |s| s.queue_resume_item_by_id(&id))
            .await
    }

    /// The run of a pack item.
    pub(super) fn open(
        &self,
        item: QueueItemRef,
        packs: &PackHost,
    ) -> Result<PackRunRef, ApiError> {
        let id = self.item_id(item)?;
        // A pack item of the journal is named after its run; an item that only lives in memory
        // (it waits for a key) has no run to open.
        let run = id
            .as_str()
            .strip_prefix("batch:")
            .and_then(|r| r.parse::<BatchId>().ok())
            .ok_or_else(|| refused("not_open"))?;
        Ok(packs.run_ref(&run))
    }

    /// The scope as the engine names it, from what the page chose.
    fn scope_of(
        scope: PrintScopeView,
        printers: &RefCell<Printers>,
    ) -> Result<PrintScope, ApiError> {
        match scope {
            PrintScopeView::All => Ok(PrintScope::All),
            PrintScopeView::Printer(choice) => {
                printer_id(choice, printers).map(PrintScope::Printer)
            }
        }
    }

    /// Print all: see the module notes.
    pub(super) async fn release_print_all(
        &self,
        scope: PrintScopeView,
        checked_paper: bool,
        port: &dyn ConfirmPort,
        packs: &PackHost,
        printers: &RefCell<Printers>,
    ) -> Result<QueueRelease, ApiError> {
        let scope = Self::scope_of(scope, printers)?;
        self.release(
            ConfirmKind::PrintQueue,
            scope,
            checked_paper,
            port,
            packs,
            printers,
        )
        .await
    }

    /// Continue one printer: see the module notes.
    pub(super) async fn release_continue_group(
        &self,
        printer: PrinterChoice,
        port: &dyn ConfirmPort,
        packs: &PackHost,
        printers: &RefCell<Printers>,
    ) -> Result<QueueRelease, ApiError> {
        let id = printer_id(printer, printers)?;
        self.release(
            ConfirmKind::ContinueQueueGroup,
            PrintScope::Printer(id),
            true,
            port,
            packs,
            printers,
        )
        .await
    }

    async fn release(
        &self,
        kind: ConfirmKind,
        scope: PrintScope,
        checked_paper: bool,
        port: &dyn ConfirmPort,
        packs: &PackHost,
        printers: &RefCell<Printers>,
    ) -> Result<QueueRelease, ApiError> {
        // From here to the end of the release (or continue) the queue counts as sending, so a
        // single print cannot start in the gap between this call and the first item reaching
        // `Running`. The guard clears the flag however the call ends.
        let _in_flight = InFlight::start(&self.releasing);
        // One sender per transport: the Print screen's single print uses its own connection, so
        // a release waits until it has returned (checked again after the window).
        if sender_busy() {
            return Err(ApiError::new(ApiErrorKind::Busy).with_code("printer_busy"));
        }
        // 1: read the queue, now, from the engine, and state it.
        let Some(read) = self.read().await? else {
            return Err(refused("nothing_to_print"));
        };
        packs.note_queue_len(read.items.len());
        let before = Facts::of(&read, &scope, kind);
        if before.items == 0 {
            return Err(refused("nothing_to_print"));
        }
        // The extra box of a large release is enforced here too: the interface only draws it.
        if kind == ConfirmKind::PrintQueue
            && needs_large_confirmation(before.prints)
            && !checked_paper
        {
            return Err(refused("large_needs_check"));
        }
        let operation = before
            .operation(kind, &scope)
            .map_err(|_| refused("not_released"))?;
        let mut summary = ConfirmSummary::new(operation.clone());
        summary.items = Some(before.items);
        summary.labels = Some(before.prints);
        summary.printers = Some(before.printers);
        summary.item_titles = before.titles.clone();
        {
            let table = printers.borrow();
            let name_of = |id: &PrinterId| {
                table
                    .by_number
                    .values()
                    .find(|(pid, _)| pid == id)
                    .map(|(_, name)| display_text(name, 80))
            };
            if let PrintScope::Printer(id) = &scope {
                summary.name = name_of(id);
            }
            summary.printer_shares = before
                .shares
                .iter()
                .map(|(id, labels)| {
                    let name = name_of(id)
                        .or_else(|| {
                            read.names
                                .iter()
                                .find(|(p, _)| p == id)
                                .map(|(_, n)| display_text(n, 80))
                        })
                        .unwrap_or_else(|| display_text("Printer", 80));
                    (name, *labels)
                })
                .collect();
        }
        summary.roll = before.roll.clone();
        // 2: the window.
        let Some(answer) = port.ask(summary) else {
            if port.refused_by_gate() {
                return Err(ApiError::dialog_busy());
            }
            return Ok(QueueRelease::Declined);
        };
        if sender_busy() {
            return Err(ApiError::new(ApiErrorKind::Busy).with_code("printer_busy"));
        }
        // 3: release, with the answer. The mint point turns it into the contract's token (the
        // revision the window stated) and the owner compares it with its own under one lock:
        // an item added, changed or moved after the read is never released unseen, and nothing
        // stays switched on.
        let running = self.engine.get().await?;
        let released = tokio::task::spawn_blocking(move || {
            let packs = running.packs().map_err(|_| {
                ReleaseError::Service(reyin::Error::new(
                    reyin::ErrorCode::EBatchState,
                    "pack service",
                ))
            })?;
            match scope {
                PrintScope::Printer(id) if kind == ConfirmKind::ContinueQueueGroup => {
                    origin::continue_queue_group(answer, &operation, &packs, &id)
                }
                scope => origin::print_queue(answer, &operation, &packs, scope),
            }
        })
        .await
        .map_err(|_| unavailable())?;
        match released {
            Ok(ReleaseOutcome::Released) => Ok(QueueRelease::Released),
            Ok(_) => Ok(QueueRelease::Changed),
            Err(ReleaseError::WrongOperation(_)) => Err(refused("not_released")),
            Err(ReleaseError::Queue(e)) => Err(queue_error(&e)),
            Err(ReleaseError::UnknownScope) => Err(refused("not_released")),
            Err(ReleaseError::Service(e)) => Err(map_core_error(&e)),
        }
    }
}

fn printer_id(choice: PrinterChoice, printers: &RefCell<Printers>) -> Result<PrinterId, ApiError> {
    printers
        .borrow()
        .by_number
        .get(&choice.index())
        .map(|(id, _)| id.clone())
        .ok_or_else(not_found)
}

/// The address and device profile a Print screen printer choice carries (made with
/// `printer_picker::encode_choice_for`). A choice without them (an old saved choice, the
/// simulator) names no printer the queue can reach. The field layout lives in one place,
/// `printer_picker::choice_fields`, so the picker and the queue cannot disagree.
pub(crate) fn known_printer(choice: &str) -> Option<(reyin::DeviceAddress, String)> {
    let (kind, address, profile) = crate::printer_picker::choice_fields(choice)?;
    Some((
        reyin::DeviceAddress {
            kind,
            address: address.to_string(),
        },
        profile.to_string(),
    ))
}

/// Whether the desktop queue must refuse this printer choice before storing an item. The queue
/// engine registers USB and network providers only (Bluetooth asks the person for permission and
/// is left to the Print screen), so a Bluetooth choice would be queued and then never sent. A
/// legacy choice with no address fields keeps the device id, whose prefix is its link kind.
pub(crate) fn queue_refuses_bluetooth(choice: &str) -> bool {
    match crate::printer_picker::choice_fields(choice) {
        Some((kind, _, _)) => {
            matches!(
                kind,
                reyin::TransportKind::Ble | reyin::TransportKind::BtClassic
            )
        }
        None => {
            let head = choice
                .split(crate::printer_picker::FIELD)
                .next()
                .unwrap_or(choice);
            let id = head.split_once('|').map_or(head, |(_, id)| id);
            id.starts_with("ble:") || id.starts_with("bt:")
        }
    }
}

/// A refusal of the queue contract, as the page sees it (a reason code, never a value).
fn queue_error(e: &reyin_model::queue::QueueError) -> ApiError {
    use reyin_model::queue::QueueError as E;
    match e {
        E::TooLarge { limit } => {
            use reyin_model::queue::QueueLimit as L;
            ApiError::new(ApiErrorKind::Limit).with_code(match limit {
                L::Items => "queue_items",
                L::Prints => "queue_prints",
                L::Spool => "queue_spool",
                L::Copies => "queue_copies",
                _ => "queue_picture_bytes",
            })
        }
        E::UnknownItem { .. } => not_found(),
        E::CopiesBelowSent { .. } => refused("copies_below_sent"),
        E::Unsupported { .. } => refused("not_supported"),
        E::InvalidState { .. } => refused("not_allowed"),
        _ => unavailable(),
    }
}

fn kind_view(kind: QueueKind) -> QueueKindView {
    match kind {
        QueueKind::Label => QueueKindView::Label,
        QueueKind::Pack => QueueKindView::Pack,
        QueueKind::Picture => QueueKindView::Picture,
        _ => QueueKindView::Batch,
    }
}

fn state_view(state: ItemState) -> ItemStateView {
    match state {
        ItemState::Pending => ItemStateView::Waiting,
        ItemState::AwaitingSecret => ItemStateView::NeedsKey,
        ItemState::Running => ItemStateView::Printing,
        ItemState::Completed => ItemStateView::Done,
        ItemState::Failed => ItemStateView::Failed,
        ItemState::Canceled => ItemStateView::Canceled,
        ItemState::NotResumable => ItemStateView::NotResumable,
        // Paused, and a state a later engine adds: nothing prints until a person acts.
        _ => ItemStateView::Paused,
    }
}

/// Whether Clear leaves the item in the list: its run or batch can still print it.
fn kept_by_clear(item: &QueueItem) -> bool {
    item.part.is_some_and(|part| part.fate != PartFate::Lost)
}

/// The item that keeps `printer` waiting although it cannot go on: only removing it helps, so it
/// is shown before any other reason the printer is held. A run goes out on all its printers at
/// once, so a printer whose next item also needs a held printer waits for the same item.
fn holder_of<'a>(printer: &PrinterId, items: &'a [QueueItem]) -> Option<&'a QueueItem> {
    let holds = |printer: &PrinterId| {
        items.iter().find(|item| {
            item.part.is_some_and(|part| part.holds_printer)
                && item.shares.iter().any(|share| &share.printer == printer)
        })
    };
    holds(printer).or_else(|| {
        let next = items.iter().find(|item| {
            let mut here = item.shares.iter().filter(|share| &share.printer == printer);
            here.any(|share| !share_ended(share.state))
        })?;
        if next.state != ItemState::Pending {
            return None;
        }
        next.shares.iter().find_map(|share| holds(&share.printer))
    })
}

fn group_view(state: &GroupState, number_in_queue: &dyn Fn(&ItemId) -> u32) -> GroupStateView {
    match state {
        GroupState::Running => GroupStateView::Running,
        GroupState::Paused(GroupPause::User) => GroupStateView::ByPerson,
        GroupState::Paused(GroupPause::Error) => GroupStateView::AfterFailure,
        GroupState::Paused(GroupPause::MediaChange { item, size }) => GroupStateView::MediaChange {
            item_number: number_in_queue(item),
            size: display_text(&size_text(size.width.0, size.length.map(|l| l.0)), 40),
        },
        GroupState::Paused(GroupPause::NeedsSecret { item }) => GroupStateView::NeedsKey {
            item_number: number_in_queue(item),
        },
        _ => GroupStateView::Other,
    }
}

/// What the queue looks like to a release: the items in scope, in order, with their prints and
/// states, for a Continue the hold of the printer, and the queue revision of that one read. The
/// window shows these facts and its digest binds the answer; the revision becomes the token the
/// owner compares under its lock.
struct Facts {
    /// The queue revision the window states; the release is refused if it changed.
    revision: QueueRevision,
    items: u32,
    prints: u64,
    printers: u32,
    roll: Option<DisplayText>,
    /// The titles of the items in scope, in order (cleaned for a window).
    titles: Vec<DisplayText>,
    /// Each printer's labels in scope, in the order the printers first appear.
    shares: Vec<(PrinterId, u64)>,
    digest: String,
}

impl Facts {
    fn of(read: &Read, scope: &PrintScope, kind: ConfirmKind) -> Self {
        let in_scope = |p: &PrinterId| match scope {
            PrintScope::Printer(only) => p == only,
            _ => true,
        };
        let mut parts: Vec<Vec<u8>> = vec![format!("{kind:?}").into_bytes()];
        let mut items = 0u32;
        let mut prints = 0u64;
        let mut printers: Vec<&PrinterId> = Vec::new();
        let mut titles: Vec<DisplayText> = Vec::new();
        let mut shares_total: Vec<(PrinterId, u64)> = Vec::new();
        for it in &read.items {
            let shares: Vec<_> = it
                .shares
                .iter()
                .filter(|s| {
                    let sent_by_kind = match kind {
                        // Print all retries a failed picture; it sends neither a run that
                        // stopped (its own panel continues it) nor an item that cannot resume.
                        ConfirmKind::PrintQueue => match s.state {
                            ItemState::Failed => it.kind == QueueKind::Picture,
                            ItemState::Paused | ItemState::NotResumable => false,
                            state => !share_ended(state),
                        },
                        _ => !share_ended(s.state),
                    };
                    in_scope(&s.printer) && sent_by_kind
                })
                .collect();
            if shares.is_empty() {
                continue;
            }
            items += 1;
            titles.push(display_text(&it.title, 80));
            // The title is part of the digest: the same count with another title is another queue.
            parts.push(it.id.as_str().as_bytes().to_vec());
            parts.push(it.title.as_bytes().to_vec());
            for s in shares {
                let remaining = if it.kind == QueueKind::Picture {
                    s.prints.saturating_sub(s.sent)
                } else {
                    s.prints
                };
                prints += remaining;
                match shares_total.iter_mut().find(|(p, _)| *p == s.printer) {
                    Some((_, n)) => *n += remaining,
                    None => shares_total.push((s.printer.clone(), remaining)),
                }
                if !printers.contains(&&s.printer) {
                    printers.push(&s.printer);
                }
                parts.push(format!("{}|{remaining}|{:?}", s.printer.0, s.state).into_bytes());
            }
        }
        let mut roll = None;
        for g in read.groups.iter().filter(|g| in_scope(&g.printer)) {
            parts.push(format!("{}|{:?}", g.printer.0, g.state).into_bytes());
            if let GroupState::Paused(GroupPause::MediaChange { size, .. }) = &g.state {
                roll = Some(display_text(
                    &size_text(size.width.0, size.length.map(|l| l.0)),
                    40,
                ));
            }
        }
        let refs: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
        Self {
            revision: read.revision,
            items,
            prints,
            printers: u32::try_from(printers.len()).unwrap_or(u32::MAX),
            roll,
            titles,
            shares: shares_total,
            digest: super::preview::sha256_hex(&refs),
        }
    }

    fn operation(
        &self,
        kind: ConfirmKind,
        scope: &PrintScope,
    ) -> Result<Operation, origin::UnknownScope> {
        let target = origin::queue_scope_target(scope)?;
        // The token's revision, not a count: the owner decides with it (Q1, Q15).
        let revision = self.revision.0;
        // The kinds are written out: the operation scan reads them (`operation_sites`).
        Ok(match kind {
            ConfirmKind::ContinueQueueGroup => Operation::new(
                ConfirmKind::ContinueQueueGroup,
                target,
                revision,
                self.digest.clone(),
            ),
            _ => Operation::new(
                ConfirmKind::PrintQueue,
                target,
                revision,
                self.digest.clone(),
            ),
        })
    }
}

/// Whether the Print screen is sending a single label now (`print::wire::SendInFlight`). Tests
/// count on their own thread instead, so parallel tests never see each other's sends.
#[cfg(not(test))]
fn sender_busy() -> bool {
    crate::print::wire::send_in_flight()
}

#[cfg(test)]
thread_local! {
    pub(super) static TEST_SENDER: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
fn sender_busy() -> bool {
    TEST_SENDER.with(Cell::get)
}

/// Marks a release or continue as in flight until it returns, so the Print screen's
/// `queue_sending` sees it even before the first item reaches `Running`.
struct InFlight<'a>(&'a Cell<bool>);

impl<'a> InFlight<'a> {
    fn start(flag: &'a Cell<bool>) -> Self {
        flag.set(true);
        Self(flag)
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

/// Whether the queue is sending: an item or a share on a printer is printing. A released item that
/// has not started yet is not counted here: the engine's list does not tell it from one that waits
/// for Print all, which is why [`InFlight`] keeps the whole release counted.
pub(crate) fn queue_is_sending(items: &[QueueItem]) -> bool {
    items.iter().any(|i| {
        i.state == ItemState::Running || i.shares.iter().any(|s| s.state == ItemState::Running)
    })
}

/// Whether an item has ended (the toolbar's count and the drawer's totals leave it out).
pub(super) fn item_ended(state: ItemState) -> bool {
    share_ended(state)
}

fn share_ended(state: ItemState) -> bool {
    matches!(
        state,
        ItemState::Completed | ItemState::Failed | ItemState::Canceled
    )
}
