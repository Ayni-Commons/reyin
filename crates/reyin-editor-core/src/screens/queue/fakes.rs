//! An in-memory queue for tests and the simulator. Every text field can be seeded with a hostile
//! string ([`FakeQueueApi::hostile`]).

use super::api::QueueApi;
use super::model::{
    GroupEntry, GroupStateView, GroupView, ItemStateView, PrintScopeView, QueueItemRef,
    QueueItemView, QueueKindView, QueueRelease, QueueTotals, QueueView, ShareView,
};
use crate::screens::api::{ApiError, ApiErrorKind, Cursor, Page, PageRequest, PrinterChoice};
use crate::screens::corpus::XSS_CORPUS;
use crate::screens::pack::api::{PackPlanHandle, PackRunRef};
use crate::screens::pack::send::{SendOptions, SendOutcome};
use crate::screens::text::display_text;
use async_trait::async_trait;
use std::cell::{Cell, RefCell};

/// What the fake was asked, for tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QueueCall {
    /// `queue_move`.
    Move(QueueItemRef, Option<QueueItemRef>),
    /// `queue_remove`.
    Remove(QueueItemRef),
    /// `queue_clear`.
    Clear,
    /// `queue_clear_done`.
    ClearDone,
    /// `queue_pause`.
    Pause,
    /// `queue_pause_group`.
    PauseGroup(PrinterChoice),
    /// `queue_set_copies`.
    SetCopies(QueueItemRef, u32),
    /// `queue_resume_item`.
    Resume(QueueItemRef),
    /// `queue_print_all`.
    PrintAll(PrintScopeView),
    /// `queue_continue_group`.
    Continue(PrinterChoice),
    /// `queue_open`.
    Open(QueueItemRef),
}

/// A scriptable queue.
pub struct FakeQueueApi {
    /// The items.
    pub items: RefCell<Vec<QueueItemView>>,
    /// The printers.
    pub groups: RefCell<Vec<GroupView>>,
    /// What Print all and Continue answer.
    pub release: Cell<QueueRelease>,
    /// Whether a copy change reports a counter gap.
    pub counter_gap: Cell<bool>,
    /// The calls, in order.
    pub log: RefCell<Vec<QueueCall>>,
}

fn share(printer: u32, name: &str, prints: u64, state: ItemStateView) -> ShareView {
    ShareView {
        printer: PrinterChoice::issue(printer),
        printer_name: display_text(name, 80),
        prints,
        sent: 0,
        state,
    }
}

fn item(
    n: u32,
    kind: QueueKindView,
    title: &str,
    shares: Vec<ShareView>,
    state: ItemStateView,
) -> QueueItemView {
    QueueItemView {
        item: QueueItemRef::issue(u64::from(n)),
        number: n,
        kind,
        title: display_text(title, 80),
        copies: u32::try_from(shares.iter().map(|s| s.prints).sum::<u64>()).unwrap_or(u32::MAX),
        sent: 0,
        prints: shares.iter().map(|s| s.prints).sum(),
        shares,
        state,
        counter_when_printing: matches!(kind, QueueKindView::Pack | QueueKindView::Batch),
        secret_present: false,
        failure: None,
        kept_by_clear: false,
    }
}

impl FakeQueueApi {
    /// An empty queue.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            items: RefCell::new(Vec::new()),
            groups: RefCell::new(Vec::new()),
            release: Cell::new(QueueRelease::Released),
            counter_gap: Cell::new(false),
            log: RefCell::new(Vec::new()),
        }
    }

    /// Three items on two printers, none started.
    #[must_use]
    pub fn new() -> Self {
        Self::seeded(
            "Order pack",
            "Spring batch",
            "Shipping printer",
            "Parcel printer",
        )
    }

    /// A queue where every text field is the `index`th hostile string.
    #[must_use]
    pub fn hostile(index: usize) -> Self {
        let h = XSS_CORPUS[index % XSS_CORPUS.len()];
        Self::seeded(h, h, h, h)
    }

    fn seeded(pack: &str, batch: &str, printer_a: &str, printer_b: &str) -> Self {
        let waiting = ItemStateView::Waiting;
        let items = vec![
            item(
                1,
                QueueKindView::Pack,
                pack,
                vec![
                    share(0, printer_a, 30, waiting),
                    share(1, printer_b, 12, waiting),
                ],
                waiting,
            ),
            item(
                2,
                QueueKindView::Batch,
                batch,
                vec![share(0, printer_a, 100, waiting)],
                waiting,
            ),
            item(
                3,
                QueueKindView::Pack,
                pack,
                vec![share(1, printer_b, 5, waiting)],
                waiting,
            ),
        ];
        let groups = vec![
            group_of(0, printer_a, &items, GroupStateView::Running),
            group_of(1, printer_b, &items, GroupStateView::Running),
        ];
        Self {
            items: RefCell::new(items),
            groups: RefCell::new(groups),
            release: Cell::new(QueueRelease::Released),
            counter_gap: Cell::new(false),
            log: RefCell::new(Vec::new()),
        }
    }

    /// The totals of the items now.
    #[must_use]
    pub fn totals_now(&self) -> QueueTotals {
        let items = self.items.borrow();
        QueueTotals {
            items: u32::try_from(items.iter().filter(|i| !i.state.ended()).count())
                .unwrap_or(u32::MAX),
            pending_prints: self
                .groups
                .borrow()
                .iter()
                .map(GroupView::pending_prints)
                .sum(),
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
}

impl Default for FakeQueueApi {
    fn default() -> Self {
        Self::new()
    }
}

/// The group of printer `number` over `items`.
#[must_use]
pub fn group_of(
    number: u32,
    name: &str,
    items: &[QueueItemView],
    state: GroupStateView,
) -> GroupView {
    GroupView {
        printer: PrinterChoice::issue(number),
        name: display_text(name, 80),
        state,
        entries: items
            .iter()
            .filter_map(|i| {
                i.shares
                    .iter()
                    .find(|s| s.printer.index() == number)
                    .map(|s| GroupEntry {
                        item: i.item,
                        number: i.number,
                        kind: i.kind,
                        title: i.title.clone(),
                        copies: i.copies,
                        sent: s.sent,
                        prints: s.prints,
                        state: s.state,
                        counter_when_printing: i.counter_when_printing,
                        secret_present: i.secret_present,
                        failure: i.failure.clone(),
                        kept_by_clear: i.kept_by_clear,
                    })
            })
            .collect(),
    }
}

fn refused(code: &'static str) -> ApiError {
    ApiError::new(ApiErrorKind::Refused).with_code(code)
}

#[async_trait(?Send)]
impl QueueApi for FakeQueueApi {
    async fn queue_add_pack(
        &self,
        _plan: PackPlanHandle,
        _options: SendOptions,
    ) -> Result<SendOutcome, ApiError> {
        Ok(SendOutcome::Queued { created: true })
    }

    async fn queue_len(&self) -> Result<u32, ApiError> {
        Ok(self.totals_now().items)
    }

    async fn queue_list(
        &self,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<QueueItemView>, ApiError> {
        let all = self.items.borrow();
        let start = usize::try_from(from).unwrap_or(usize::MAX).min(all.len());
        let end = start.saturating_add(page.limit() as usize).min(all.len());
        let next = (end < all.len()).then(|| Cursor::new(end.to_string()));
        Ok(Page::new(
            all[start..end].to_vec(),
            page,
            next,
            Some(all.len() as u64),
        ))
    }

    async fn queue_view(&self, page: PageRequest) -> Result<QueueView, ApiError> {
        let items = self.queue_list(0, page).await?;
        Ok(QueueView {
            more: items.next.is_some(),
            items: items.items().to_vec(),
            groups: self.groups.borrow().clone(),
            totals: self.totals_now(),
        })
    }

    async fn queue_groups(&self) -> Result<Vec<GroupView>, ApiError> {
        Ok(self.groups.borrow().clone())
    }

    async fn queue_totals(&self) -> Result<QueueTotals, ApiError> {
        Ok(self.totals_now())
    }

    async fn queue_move(
        &self,
        item: QueueItemRef,
        before: Option<QueueItemRef>,
    ) -> Result<(), ApiError> {
        self.log.borrow_mut().push(QueueCall::Move(item, before));
        let mut items = self.items.borrow_mut();
        let from = items
            .iter()
            .position(|i| i.item == item)
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        let moved = items.remove(from);
        let to = match before {
            Some(b) => items
                .iter()
                .position(|i| i.item == b)
                .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?,
            None => items.len(),
        };
        items.insert(to, moved);
        for (n, i) in items.iter_mut().enumerate() {
            i.number = u32::try_from(n + 1).unwrap_or(u32::MAX);
        }
        Ok(())
    }

    async fn queue_remove(&self, item: QueueItemRef) -> Result<(), ApiError> {
        self.log.borrow_mut().push(QueueCall::Remove(item));
        let mut items = self.items.borrow_mut();
        let at = items
            .iter()
            .position(|i| i.item == item)
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        if items[at].state == ItemStateView::Printing {
            return Err(refused("item_printing"));
        }
        items.remove(at);
        Ok(())
    }

    async fn queue_clear(&self) -> Result<(), ApiError> {
        self.log.borrow_mut().push(QueueCall::Clear);
        self.items.borrow_mut().retain(|i| !i.state.not_started());
        Ok(())
    }

    async fn queue_clear_done(&self) -> Result<(), ApiError> {
        self.log.borrow_mut().push(QueueCall::ClearDone);
        self.items
            .borrow_mut()
            .retain(|i| i.state != ItemStateView::Done);
        Ok(())
    }

    async fn queue_pause(&self) -> Result<(), ApiError> {
        self.log.borrow_mut().push(QueueCall::Pause);
        for g in self.groups.borrow_mut().iter_mut() {
            if g.state == GroupStateView::Running {
                g.state = GroupStateView::ByPerson;
            }
        }
        Ok(())
    }

    async fn queue_pause_group(&self, printer: PrinterChoice) -> Result<(), ApiError> {
        self.log.borrow_mut().push(QueueCall::PauseGroup(printer));
        for g in self.groups.borrow_mut().iter_mut() {
            if g.printer == printer {
                if g.state == GroupStateView::Running {
                    g.state = GroupStateView::ByPerson;
                }
                return Ok(());
            }
        }
        Err(ApiError::new(ApiErrorKind::NotFound))
    }

    async fn queue_set_copies(&self, item: QueueItemRef, copies: u32) -> Result<bool, ApiError> {
        self.log
            .borrow_mut()
            .push(QueueCall::SetCopies(item, copies));
        let mut items = self.items.borrow_mut();
        let it = items
            .iter_mut()
            .find(|i| i.item == item)
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        if !it.copies_editable() {
            return Err(refused("item_started"));
        }
        it.copies = copies;
        it.prints = u64::from(copies);
        for share in it.shares.iter_mut() {
            share.prints = u64::from(copies);
        }
        Ok(self.counter_gap.get())
    }

    async fn queue_resume_item(&self, item: QueueItemRef) -> Result<(), ApiError> {
        self.log.borrow_mut().push(QueueCall::Resume(item));
        let mut items = self.items.borrow_mut();
        let it = items
            .iter_mut()
            .find(|i| i.item == item)
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        if matches!(it.kind, QueueKindView::Pack | QueueKindView::Batch) {
            return Err(refused("item_run"));
        }
        if it.state != ItemStateView::Failed {
            return Err(refused("item_not_failed"));
        }
        it.state = ItemStateView::Waiting;
        it.failure = None;
        for share in it.shares.iter_mut() {
            share.state = ItemStateView::Waiting;
        }
        drop(items);
        for g in self.groups.borrow_mut().iter_mut() {
            if g.state == GroupStateView::AfterFailure {
                g.state = GroupStateView::Running;
            }
        }
        Ok(())
    }

    async fn queue_print_all(
        &self,
        scope: PrintScopeView,
        _checked_paper: bool,
    ) -> Result<QueueRelease, ApiError> {
        self.log.borrow_mut().push(QueueCall::PrintAll(scope));
        Ok(self.release.get())
    }

    async fn queue_continue_group(&self, printer: PrinterChoice) -> Result<QueueRelease, ApiError> {
        self.log.borrow_mut().push(QueueCall::Continue(printer));
        Ok(self.release.get())
    }

    async fn queue_open(&self, item: QueueItemRef) -> Result<PackRunRef, ApiError> {
        self.log.borrow_mut().push(QueueCall::Open(item));
        let items = self.items.borrow();
        match items.iter().find(|i| i.item == item) {
            Some(i) if i.can_open() => Ok(PackRunRef::issue(item.id())),
            Some(_) => Err(refused("not_open")),
            None => Err(ApiError::new(ApiErrorKind::NotFound)),
        }
    }
}
