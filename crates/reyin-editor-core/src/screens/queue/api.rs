//! The print queue as the screens see it. It has `queue_add_pack` and `queue_len`,
//! and the list, the printers' groups, move, remove, clear, pause, Print all, Continue
//! and Open; P3b of decision D2 adds the rest of the drawer's actions (`set_copies`,
//! `clear_done`, `pause_group`, `resume_item`) and makes the desktop drawer one list.
//!
//! An item and a printer are numbers the host issues ([`QueueItemRef`], [`PrinterChoice`]); the
//! page never names an item or a printer of the engine, and never sends a digest. The two calls
//! that make labels go out ([`QueueApi::queue_print_all`], [`QueueApi::queue_continue_group`]) ask
//! the person in a window of the operating system first.

use super::model::{
    GroupView, PictureRequest, PrintScopeView, QueueItemRef, QueueItemView, QueueRelease,
    QueueTotals, QueueView,
};
use crate::screens::api::{ApiError, Page, PageRequest, PrinterChoice};
use crate::screens::pack::api::{PackPlanHandle, PackRunRef};
use crate::screens::pack::send::{SendOptions, SendOutcome};
use async_trait::async_trait;

/// The calls of [`QueueApi`] that make labels go out. Each asks the person in a window of the
/// operating system, bound to what the host read (the scope or the printer, and the items and
/// prints in it).
pub const CONFIRMED_QUEUE_CALLS: [&str; 3] =
    ["queue_add_pack", "queue_print_all", "queue_continue_group"];

/// The calls of [`QueueApi`] that change the queue and are **not** confirmed by a native window,
/// with what they change. None of them sends a label to a printer. Every other call reads, or is
/// in [`CONFIRMED_QUEUE_CALLS`].
pub const UNCONFIRMED_QUEUE_CALLS: [(&str, &str); 10] = [
    (
        "queue_add_picture",
        "keeps a label for later; it waits for Print all",
    ),
    (
        "queue_note_loaded",
        "notes the label size a single print used on its printer",
    ),
    ("queue_move", "the order of items that have not started"),
    ("queue_remove", "takes an item that is not printing out"),
    (
        "queue_clear",
        "takes every item that has not started out, except a part its own run can still print",
    ),
    ("queue_clear_done", "takes every completed item out"),
    ("queue_pause", "holds every printer; nothing more is sent"),
    (
        "queue_pause_group",
        "holds one printer; its copy in flight finishes",
    ),
    (
        "queue_set_copies",
        "changes the copies of a label or picture item that has not started",
    ),
    (
        "queue_resume_item",
        "makes a failed picture wait again; it still waits for a release (a run is refused)",
    ),
];

/// The print queue, as the screens use it.
#[async_trait(?Send)]
pub trait QueueApi {
    /// Add the plan to the queue. Same confirmation as `PackApi::start_pack`; nothing prints.
    async fn queue_add_pack(
        &self,
        plan: PackPlanHandle,
        options: SendOptions,
    ) -> Result<SendOutcome, ApiError>;

    /// Keep a rendered label for later (the Print screen's "Add to queue"). Nothing prints: the
    /// item waits until Print all. The default refuses: a host without the core queue (the web
    /// build) keeps its own label queue.
    async fn queue_add_picture(&self, picture: PictureRequest) -> Result<QueueItemRef, ApiError> {
        let _ = picture;
        Err(ApiError::new(
            crate::screens::api::ApiErrorKind::Unavailable,
        ))
    }

    /// The Print screen printed a label of this size on its printer: the queue's roll question
    /// starts from it (a later item of another size asks to change the roll). Nothing prints.
    /// The default does nothing.
    async fn queue_note_loaded(
        &self,
        printer: String,
        width_um: i32,
        length_um: i32,
    ) -> Result<(), ApiError> {
        let _ = (printer, width_um, length_um);
        Ok(())
    }

    /// Whether the queue is sending to a printer now (an item printing, or a released printer
    /// with work left). The Print screen does not send a single label while it is, so the two
    /// never use one printer at the same time. Never starts the engine; the default says no.
    async fn queue_sending(&self) -> Result<bool, ApiError> {
        Ok(false)
    }

    /// How many items wait in the queue.
    async fn queue_len(&self) -> Result<u32, ApiError>;

    /// A page of the items in queue order (never longer than `QUEUE_PAGE`).
    async fn queue_list(
        &self,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<QueueItemView>, ApiError>;

    /// The first page of the items, the printers' groups and the totals from **one** read of the
    /// queue, so the three agree (the drawer's refresh uses this and no other read).
    async fn queue_view(&self, page: PageRequest) -> Result<QueueView, ApiError>;

    /// The printers and what each waits for.
    async fn queue_groups(&self) -> Result<Vec<GroupView>, ApiError>;

    /// What the whole queue holds.
    async fn queue_totals(&self) -> Result<QueueTotals, ApiError>;

    /// Move an item before another (`None`: to the end). Only items that have not started move.
    async fn queue_move(
        &self,
        item: QueueItemRef,
        before: Option<QueueItemRef>,
    ) -> Result<(), ApiError>;

    /// Take an item out of the queue. An item that is printing stays.
    async fn queue_remove(&self, item: QueueItemRef) -> Result<(), ApiError>;

    /// Take out every item that has not started.
    async fn queue_clear(&self) -> Result<(), ApiError>;

    /// Take out every item that has ended (done, failed or canceled).
    async fn queue_clear_done(&self) -> Result<(), ApiError>;

    /// Hold every printer. What is being sent finishes.
    async fn queue_pause(&self) -> Result<(), ApiError>;

    /// Hold one printer. Its copy in flight finishes and nothing more is sent to it until a
    /// person continues it.
    async fn queue_pause_group(&self, printer: PrinterChoice) -> Result<(), ApiError>;

    /// Change the copies of a label or picture item that has not started (a picture may also be
    /// failed, before its retry). A secret label and a run are refused: the first keeps its
    /// request only for its job, the second's copies belong to its plan. Answers whether the
    /// template's counter now shows a gap (the canceled copies' numbers are not given out again).
    async fn queue_set_copies(&self, item: QueueItemRef, copies: u32) -> Result<bool, ApiError>;

    /// Make a failed **picture** wait again, keeping the copies already sent. It prints with the
    /// next Print all or Continue of its printer; this sends nothing. A run is refused: resuming
    /// it would submit waiting work without a token, so a run is retried in its own run panel and
    /// released by Continue.
    async fn queue_resume_item(&self, item: QueueItemRef) -> Result<(), ApiError>;

    /// Print the queue, in order, for all printers or one. The host asks the person in a window
    /// of the operating system, reads the queue before and after the answer, and refuses with
    /// [`QueueRelease::Changed`] when it is not the same; the release itself compares and prints in
    /// one step, once, and leaves nothing switched on. Over `CONFIRM_LARGE_PRINTS` prints in
    /// scope the host refuses unless `checked_paper` (the box "I checked the printers and paper")
    /// is true, whatever the interface showed.
    async fn queue_print_all(
        &self,
        scope: PrintScopeView,
        checked_paper: bool,
    ) -> Result<QueueRelease, ApiError>;

    /// Let one printer go on after a failure, a roll change or a pause. Asks like Print all.
    async fn queue_continue_group(&self, printer: PrinterChoice) -> Result<QueueRelease, ApiError>;

    /// The run of a pack item, for its own recovery choices (`PackApi::pack_run_status`).
    async fn queue_open(&self, item: QueueItemRef) -> Result<PackRunRef, ApiError>;
}
