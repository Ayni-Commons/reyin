//! In-memory [`PackApi`] and [`QueueApi`] for tests and the simulator. Every text field can be
//! seeded with a hostile string ([`FakePackApi::hostile`]).

use super::api::{GroupRef, PackApi, PackPlanHandle, PackRef, PackRequest, PackRunRef};
use super::check::{
    EntryRow, EntryStateView, GroupRow, GroupState, MemberTotal, PackBlockingView, PackNoticeView,
    PackSummary, PrinterTotal,
};
use super::entry::{EntryField, EntryFieldFlag, EntryForm};
use super::key::{KeyPrompt, SecretInput};
use super::list::{FitBand, FitRow, PackRow, PackShape};
use super::match_step::{MemberCard, MemberProblem, RoleView, ShapeCheck};
use super::send::{
    PackRunAction, PackRunPhase, PackRunView, RecoveredRun, SendOptions, SendOutcome,
};
use crate::screens::api::{
    ApiError, ApiErrorKind, Cursor, Page, PageRequest, PrinterChoice, TableHandle,
};
use crate::screens::batch::preview_step::{DrawingAnswer, DrawingReason, RowText};
use crate::screens::corpus::XSS_CORPUS;
use crate::screens::queue::fakes::FakeQueueApi;
use crate::screens::queue::model::{
    GroupView, PrintScopeView, QueueItemRef, QueueItemView, QueueRelease, QueueTotals,
};
use crate::screens::queue::{QueueApi, QueueView};
use crate::screens::text::display_text;
use async_trait::async_trait;
use std::cell::{Cell, RefCell};

/// What the fake was asked, for tests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackCall {
    /// `start_pack`.
    Start(SendOptions),
    /// `queue_add_pack`.
    Queue(SendOptions),
    /// `pack_run_control`.
    Control(PackRunAction),
    /// `start_pack_with_key`: whether a key was handed over, and nothing of it (no value, no
    /// length, no hash).
    StartWithKey {
        /// The options.
        options: SendOptions,
        /// A key was in the buffer.
        had_key: bool,
    },
    /// `duplicate_pack`: the number of the source and whether a name was given.
    Duplicate(PackRef),
    /// `plan_entered`: the pack, and nothing of the form.
    PlanEntered(PackRef),
    /// `entry_drawing`: the entry number and the draw number.
    EntryDrawing(u32, u64),
}

/// A scriptable pack API.
pub struct FakePackApi {
    /// The saved packs.
    pub packs: RefCell<Vec<PackRow>>,
    /// What `rank_for` answers.
    pub fits: RefCell<Vec<FitRow>>,
    /// What `shape_check` answers.
    pub shape: RefCell<ShapeCheck>,
    /// What `member_match` answers.
    pub cards: RefCell<Vec<MemberCard>>,
    /// What `printer_roles` answers.
    pub roles: RefCell<Vec<RoleView>>,
    /// What `plan_pack` answers.
    pub summary: RefCell<Result<PackSummary, ApiError>>,
    /// The groups of the plan.
    pub groups: RefCell<Vec<GroupRow>>,
    /// The entries of every group.
    pub entries: RefCell<Vec<EntryRow>>,
    /// What a send answers.
    pub send: RefCell<SendOutcome>,
    /// The run's view.
    pub run: RefCell<PackRunView>,
    /// What `recovered_runs` answers.
    pub recovered: RefCell<Vec<RecoveredRun>>,
    /// The queue's length.
    pub queued: Cell<u32>,
    /// The calls, in order.
    pub log: RefCell<Vec<PackCall>>,
    /// What `entry_drawing` answers for every entry; `None`: a small fixed picture for a ready
    /// entry and [`DrawingReason::EntryNotPrinted`] for another.
    pub drawing: RefCell<Option<DrawingAnswer>>,
    /// The rest of the queue: the list, the printers and the drawer's calls.
    pub queue: FakeQueueApi,
}

fn sample_summary(name: &str, labels: u64, prints: u64, invalid: u64) -> PackSummary {
    PackSummary {
        plan: PackPlanHandle::issue(1),
        pack_name: display_text(name, 80),
        entries: labels + invalid,
        labels,
        prints,
        invalid,
        skipped: 1,
        groups: 3,
        key_empty_rows: 0,
        members: vec![MemberTotal {
            member: display_text("Shipping label", 80),
            labels,
            invalid,
            skipped: 1,
        }],
        printers: vec![PrinterTotal {
            printer: display_text("Shipping printer", 80),
            labels,
            prints,
        }],
        blocking: Vec::new(),
        notices: Vec::new(),
        has_counters: false,
        secret_present: false,
        key_prompt: None,
    }
}

impl FakePackApi {
    /// A fake with two packs and a plan of 14 labels and 17 prints.
    #[must_use]
    pub fn new() -> Self {
        Self::seeded(
            "Order pack",
            "Shipping label",
            "order-1",
            "Shipping printer",
            &[],
        )
    }

    /// A fake where every text field is the `index`th hostile string.
    #[must_use]
    pub fn hostile(index: usize) -> Self {
        let h = XSS_CORPUS[index % XSS_CORPUS.len()];
        // The fit list names a missing member too (`FitRow.missing_members`), so the ranked list is
        // drawn from the seed and not from a separate call.
        let mut fake = Self::seeded(h, h, h, h, &[h, h]);
        fake.queue = FakeQueueApi::hostile(index);
        fake
    }

    fn seeded(pack: &str, member: &str, key: &str, role: &str, missing: &[&str]) -> Self {
        let id = PackRef::issue(1);
        let mut summary = sample_summary(pack, 14, 17, 0);
        summary.members[0].member = display_text(member, 80);
        summary.printers[0].printer = display_text(role, 80);
        Self {
            packs: RefCell::new(vec![
                PackRow::new(
                    id,
                    pack,
                    Some(pack),
                    &[member, member],
                    PackShape::Grouped,
                    Some(pack),
                ),
                PackRow::new(
                    PackRef::issue(2),
                    "Broken",
                    None,
                    &[],
                    PackShape::Rows,
                    None,
                )
                .unreadable(),
            ]),
            fits: RefCell::new(vec![FitRow::new(id, pack, FitBand::Strong, missing)]),
            shape: RefCell::new(ShapeCheck::Fits),
            cards: RefCell::new(vec![MemberCard::new(
                member,
                vec![MemberProblem::missing(member)],
            )]),
            roles: RefCell::new(vec![RoleView::new(
                role,
                Some((PrinterChoice::issue(0), role)),
                false,
            )]),
            summary: RefCell::new(Ok(summary)),
            groups: RefCell::new(vec![GroupRow::new(
                GroupRef::issue(1),
                1,
                key,
                2,
                GroupState::Ready,
            )]),
            entries: RefCell::new(vec![
                EntryRow {
                    number: 1,
                    member: display_text(member, 80),
                    copies: 1,
                    state: EntryStateView::Ready,
                    texts: vec![RowText::new(key, key), RowText::masked(key)],
                    source_rows: vec![1, 2],
                },
                EntryRow {
                    number: 2,
                    member: display_text(member, 80),
                    copies: 0,
                    state: EntryStateView::skipped("copies-zero"),
                    texts: Vec::new(),
                    source_rows: vec![2],
                },
            ]),
            send: RefCell::new(SendOutcome::Started {
                run: PackRunRef::issue(1),
                created: true,
            }),
            run: RefCell::new(PackRunView {
                title: display_text(pack, 80),
                phase: PackRunPhase::Printing,
                total: 14,
                done: 3,
                failed: 0,
            }),
            recovered: RefCell::new(Vec::new()),
            queued: Cell::new(0),
            log: RefCell::new(Vec::new()),
            drawing: RefCell::new(None),
            queue: FakeQueueApi::new(),
        }
    }

    /// A fake whose first pack takes the entry form (the built-in key backup set of the host).
    pub fn with_entry_form(&self) {
        if let Some(first) = self.packs.borrow_mut().first_mut() {
            first.entry_form = true;
        }
    }

    /// A plan of a pack that asks for one key at print time (a private key of several lines).
    pub fn ask_for_key(&self) {
        self.edit_summary(|s| {
            s.secret_present = true;
            s.key_prompt = Some(KeyPrompt::new("Private key", true));
        });
    }

    /// A plan with these counts.
    pub fn set_counts(&self, labels: u64, prints: u64, invalid: u64) {
        *self.summary.borrow_mut() = Ok(sample_summary("Order pack", labels, prints, invalid));
    }

    /// The plan's summary, edited.
    pub fn edit_summary(&self, f: impl FnOnce(&mut PackSummary)) {
        if let Ok(s) = self.summary.borrow_mut().as_mut() {
            f(s);
        }
    }

    /// A blocking finding and a notice, so a screen shows both.
    pub fn add_findings(&self) {
        self.edit_summary(|s| {
            s.blocking.push(PackBlockingView::from_slug(
                "driver_not_automation_safe",
                Some("P"),
            ));
            s.notices
                .push(PackNoticeView::from_slug("template-changed"));
        });
    }
}

impl Default for FakePackApi {
    fn default() -> Self {
        Self::new()
    }
}

fn page<T: Clone>(items: &[T], from: u64, request: PageRequest) -> Page<T> {
    let from = usize::try_from(from).unwrap_or(usize::MAX).min(items.len());
    let slice: Vec<T> = items[from..]
        .iter()
        .take(request.limit() as usize)
        .cloned()
        .collect();
    let end = from + slice.len();
    let next = (end < items.len()).then(|| Cursor::new(end.to_string()));
    Page::new(slice, request, next, Some(items.len() as u64))
}

#[async_trait(?Send)]
impl PackApi for FakePackApi {
    async fn list_packs(&self, from: u64, request: PageRequest) -> Result<Page<PackRow>, ApiError> {
        Ok(page(&self.packs.borrow(), from, request))
    }
    async fn rank_for(&self, _table: TableHandle) -> Result<Vec<FitRow>, ApiError> {
        Ok(self.fits.borrow().clone())
    }
    async fn shape_check(&self, _p: PackRef, _t: TableHandle) -> Result<ShapeCheck, ApiError> {
        Ok(self.shape.borrow().clone())
    }
    async fn member_match(
        &self,
        _p: PackRef,
        _t: TableHandle,
    ) -> Result<Vec<MemberCard>, ApiError> {
        Ok(self.cards.borrow().clone())
    }
    async fn printer_roles(&self, _p: PackRef) -> Result<Vec<RoleView>, ApiError> {
        Ok(self.roles.borrow().clone())
    }
    async fn bind_role(
        &self,
        _p: PackRef,
        role: u32,
        printer: PrinterChoice,
    ) -> Result<Vec<RoleView>, ApiError> {
        let mut roles = self.roles.borrow_mut();
        let r = roles
            .get_mut(role as usize)
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        r.printer = Some(printer);
        Ok(roles.clone())
    }
    async fn plan_pack(&self, _r: PackRequest) -> Result<PackSummary, ApiError> {
        self.summary.borrow().clone()
    }
    fn entry_check_field(&self, _field: EntryField, text: &str) -> EntryFieldFlag {
        // A stand-in for the engine's table: the PEM armour of a private key and nothing else.
        let upper = text.to_ascii_uppercase();
        if upper.contains("-----BEGIN ") && upper.contains("PRIVATE KEY") {
            EntryFieldFlag::PrivateKeyShape
        } else {
            EntryFieldFlag::Clear
        }
    }
    async fn plan_entered(&self, pack: PackRef, form: EntryForm) -> Result<PackSummary, ApiError> {
        // Only that a form came; the form is dropped (and wiped) at the end of this call.
        drop(form);
        self.log.borrow_mut().push(PackCall::PlanEntered(pack));
        self.summary.borrow().clone()
    }
    fn cancel_pack_plan(&self) {}
    async fn pack_groups(
        &self,
        _plan: PackPlanHandle,
        from: u64,
        request: PageRequest,
    ) -> Result<Page<GroupRow>, ApiError> {
        Ok(page(&self.groups.borrow(), from, request))
    }
    async fn pack_entries(
        &self,
        _plan: PackPlanHandle,
        _g: GroupRef,
        from: u64,
        request: PageRequest,
    ) -> Result<Page<EntryRow>, ApiError> {
        Ok(page(&self.entries.borrow(), from, request))
    }
    async fn pack_problem_entries(
        &self,
        _plan: PackPlanHandle,
        from: u64,
        request: PageRequest,
    ) -> Result<Page<EntryRow>, ApiError> {
        let problems: Vec<EntryRow> = self
            .entries
            .borrow()
            .iter()
            .filter(|e| e.state != EntryStateView::Ready)
            .cloned()
            .collect();
        Ok(page(&problems, from, request))
    }
    async fn entry_drawing(
        &self,
        _plan: PackPlanHandle,
        entry_no: u32,
        draw_no: u64,
    ) -> Result<DrawingAnswer, ApiError> {
        self.log
            .borrow_mut()
            .push(PackCall::EntryDrawing(entry_no, draw_no));
        if let Some(answer) = self.drawing.borrow().clone() {
            return Ok(answer);
        }
        let ready = self
            .entries
            .borrow()
            .iter()
            .find(|e| e.number == entry_no)
            .map(|e| e.state == EntryStateView::Ready)
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        Ok(if ready {
            DrawingAnswer::Drawn(crate::screens::fakes::fake_drawing())
        } else {
            DrawingAnswer::Reason(DrawingReason::EntryNotPrinted)
        })
    }
    fn release_pack_plan(&self, _plan: PackPlanHandle) {}
    async fn start_pack(
        &self,
        _plan: PackPlanHandle,
        options: SendOptions,
    ) -> Result<SendOutcome, ApiError> {
        self.log.borrow_mut().push(PackCall::Start(options));
        Ok(*self.send.borrow())
    }
    async fn start_pack_with_key(
        &self,
        _plan: PackPlanHandle,
        options: SendOptions,
        key: SecretInput,
    ) -> Result<SendOutcome, ApiError> {
        // Only whether a key came; the buffer is dropped (and wiped) at the end of this call.
        let had_key = !key.is_empty();
        drop(key);
        self.log
            .borrow_mut()
            .push(PackCall::StartWithKey { options, had_key });
        Ok(*self.send.borrow())
    }
    async fn duplicate_pack(&self, pack: PackRef, name: &str) -> Result<PackRef, ApiError> {
        self.log.borrow_mut().push(PackCall::Duplicate(pack));
        let next = PackRef::issue(self.packs.borrow().len() as u64 + 10);
        self.packs
            .borrow_mut()
            .push(PackRow::new(next, name, None, &[], PackShape::Rows, None));
        Ok(next)
    }
    async fn pack_run_status(&self, _r: PackRunRef) -> Result<PackRunView, ApiError> {
        Ok(self.run.borrow().clone())
    }
    async fn pack_run_control(
        &self,
        _r: PackRunRef,
        action: PackRunAction,
    ) -> Result<Option<PackRunView>, ApiError> {
        self.log.borrow_mut().push(PackCall::Control(action));
        Ok(Some(self.run.borrow().clone()))
    }

    async fn recovered_runs(&self) -> Result<Vec<RecoveredRun>, ApiError> {
        Ok(self.recovered.borrow().clone())
    }
}

#[async_trait(?Send)]
impl QueueApi for FakePackApi {
    async fn queue_add_pack(
        &self,
        _plan: PackPlanHandle,
        options: SendOptions,
    ) -> Result<SendOutcome, ApiError> {
        self.log.borrow_mut().push(PackCall::Queue(options));
        self.queued.set(self.queued.get() + 1);
        Ok(SendOutcome::Queued { created: true })
    }
    async fn queue_len(&self) -> Result<u32, ApiError> {
        Ok(self.queued.get())
    }
    async fn queue_list(
        &self,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<QueueItemView>, ApiError> {
        self.queue.queue_list(from, page).await
    }
    async fn queue_groups(&self) -> Result<Vec<GroupView>, ApiError> {
        self.queue.queue_groups().await
    }
    async fn queue_totals(&self) -> Result<QueueTotals, ApiError> {
        self.queue.queue_totals().await
    }
    async fn queue_move(
        &self,
        item: QueueItemRef,
        before: Option<QueueItemRef>,
    ) -> Result<(), ApiError> {
        self.queue.queue_move(item, before).await
    }
    async fn queue_remove(&self, item: QueueItemRef) -> Result<(), ApiError> {
        self.queue.queue_remove(item).await
    }
    async fn queue_clear(&self) -> Result<(), ApiError> {
        self.queue.queue_clear().await
    }
    async fn queue_clear_done(&self) -> Result<(), ApiError> {
        self.queue.queue_clear_done().await
    }
    async fn queue_pause(&self) -> Result<(), ApiError> {
        self.queue.queue_pause().await
    }
    async fn queue_pause_group(&self, printer: PrinterChoice) -> Result<(), ApiError> {
        self.queue.queue_pause_group(printer).await
    }
    async fn queue_set_copies(&self, item: QueueItemRef, copies: u32) -> Result<bool, ApiError> {
        self.queue.queue_set_copies(item, copies).await
    }
    async fn queue_resume_item(&self, item: QueueItemRef) -> Result<(), ApiError> {
        self.queue.queue_resume_item(item).await
    }
    async fn queue_view(&self, page: PageRequest) -> Result<QueueView, ApiError> {
        self.queue.queue_view(page).await
    }
    async fn queue_print_all(
        &self,
        scope: PrintScopeView,
        checked_paper: bool,
    ) -> Result<QueueRelease, ApiError> {
        self.queue.queue_print_all(scope, checked_paper).await
    }
    async fn queue_continue_group(&self, printer: PrinterChoice) -> Result<QueueRelease, ApiError> {
        self.queue.queue_continue_group(printer).await
    }
    async fn queue_open(&self, item: QueueItemRef) -> Result<PackRunRef, ApiError> {
        self.queue.queue_open(item).await
    }
}
