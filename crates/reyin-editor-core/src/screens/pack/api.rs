//! What the pack flow asks of the host: [`PackApi`] and what crosses it.
//!
//! A pack, a plan, a group and a run are opaque numbers the host issues; no id, path or key comes
//! from the page. A data file reaches the flow only through the batch flow's file picker
//! (`BatchApi::pick_file`): the flow holds the [`TableHandle`] it returned.

use super::check::{EntryRow, GroupRow, PackSummary};
use super::entry::{EntryField, EntryFieldFlag, EntryForm};
use super::key::SecretInput;
use super::list::{FitRow, PackRow};
use super::match_step::{MemberCard, RoleView, ShapeCheck};
use super::send::{PackRunAction, PackRunView, RecoveredRun, SendOptions, SendOutcome};
use crate::screens::api::{ApiError, Page, PageRequest, PrinterChoice, TableHandle};
use crate::screens::batch::preview_step::DrawingAnswer;
use async_trait::async_trait;

macro_rules! handle {
    ($(#[$doc:meta])* $name:ident($ty:ty)) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub struct $name($ty);
        impl $name {
            /// Make a handle. Host adapters and fakes only (scan test).
            #[must_use]
            pub const fn issue(id: $ty) -> Self {
                Self(id)
            }
            /// The number, for the host's own table.
            #[must_use]
            pub const fn id(self) -> $ty {
                self.0
            }
        }
    };
}

handle!(
    /// A saved pack, named by a number the host made for this session.
    PackRef(u64)
);
handle!(
    /// A pack plan the host holds; the rows stay in the host.
    PackPlanHandle(u64)
);
handle!(
    /// One job (group) of a plan.
    GroupRef(u32)
);
handle!(
    /// A pack run of the editor's own engine.
    PackRunRef(u64)
);

/// The calls of [`PackApi`] and [`crate::screens::queue::QueueApi`] that change something and are
/// **not** confirmed by a native window, with what they change. Every other state-changing call
/// asks the person first (`start_pack`, `queue_add_pack`, and Continue of `pack_run_control`).
/// Remembering printers is not a call: it is a side effect of a confirmed send.
pub const UNCONFIRMED_PACK_CALLS: [(&str, &str); 13] = [
    ("bind_role", "the printer of a role, for this run only"),
    ("plan_pack", "the held plan; prints nothing"),
    (
        "plan_entered",
        "the held plan of typed public fields; prints nothing and takes no key",
    ),
    ("cancel_pack_plan", "stops a plan that is running"),
    ("release_pack_plan", "lets go of the held plan"),
    (
        "duplicate_pack",
        "a new saved pack from a copy; prints nothing",
    ),
    (
        "open_pack_file",
        "reads a chosen pack file into memory and holds it for review; stores nothing",
    ),
    ("check_pack_draft", "checks a draft; writes nothing"),
    (
        "save_pack",
        "writes one validated, size-bounded pack file under an id the host made, or over the pack the edit was opened for if it is unchanged; cannot touch a built-in pack, print or hold a secret",
    ),
    (
        "save_pack_matching",
        "writes a validated copy of a pack with the matching of the held file; reads no cell",
    ),
    (
        "export_pack",
        "writes a pack file only to the path the native save window returned",
    ),
    ("pack_run_control Pause", "pauses a run"),
    (
        "pack_run_control Stop and RetryFailed",
        "stops a run; puts failed labels in again",
    ),
];

/// What the person asks to plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackRequest {
    /// The pack.
    pub pack: PackRef,
    /// The table the host holds.
    pub table: TableHandle,
}

/// The pack flow, as the screens see it.
#[async_trait(?Send)]
pub trait PackApi {
    /// A page of the saved packs. A page is never longer than `PACK_PAGE`; a pack file that cannot
    /// be read is a row of its own.
    async fn list_packs(&self, from: u64, page: PageRequest) -> Result<Page<PackRow>, ApiError>;

    /// The packs that fit the held table, best first (strong and close fits only).
    async fn rank_for(&self, table: TableHandle) -> Result<Vec<FitRow>, ApiError>;

    /// Does the held table have the shape the pack needs?
    async fn shape_check(&self, pack: PackRef, table: TableHandle) -> Result<ShapeCheck, ApiError>;

    /// The members of the pack against the table: only the problems are listed.
    async fn member_match(
        &self,
        pack: PackRef,
        table: TableHandle,
    ) -> Result<Vec<MemberCard>, ApiError>;

    /// The printer roles of the pack with the printer each is bound to now (a remembered binding,
    /// or none).
    async fn printer_roles(&self, pack: PackRef) -> Result<Vec<RoleView>, ApiError>;

    /// Bind a role to a printer for this run only.
    async fn bind_role(
        &self,
        pack: PackRef,
        role: u32,
        printer: PrinterChoice,
    ) -> Result<Vec<RoleView>, ApiError>;

    /// Plan the pack run (asynchronous; [`PackApi::cancel_pack_plan`] ends it with the code
    /// `E-CANCELLED`). The plan is made under the unattended origin: it prints nothing and mints
    /// nothing. One plan at a time: a new one releases the old.
    async fn plan_pack(&self, request: PackRequest) -> Result<PackSummary, ApiError>;

    /// The live check of one public field of the entry form (LP-844): does the text have the
    /// shape of a private key, or is it longer than that field takes? The answer is a state word and never the text, and the text is not
    /// kept, logged or returned. One table of shapes serves every check (the engine's).
    fn entry_check_field(&self, field: EntryField, text: &str) -> EntryFieldFlag;

    /// Plan the built-in key backup set from the public fields typed in the entry form.
    /// **The host builds the table from the fields**; the caller never passes one. The pack must be
    /// the built-in key backup set and no field may have the shape of a private key, or the call
    /// is refused with a code before anything is planned. The plan is made under the editor-typed
    /// origin and holds no key: the key is asked at print time ([`PackApi::start_pack_with_key`]).
    /// The form is moved in and wiped when the call ends. One plan at a time: a new one releases
    /// the old.
    async fn plan_entered(&self, pack: PackRef, form: EntryForm) -> Result<PackSummary, ApiError>;

    /// Stop a plan that is running. Safe when none runs.
    fn cancel_pack_plan(&self);

    /// A page of the plan's jobs (never longer than `PLAN_ROW_PAGE_CAP`).
    async fn pack_groups(
        &self,
        plan: PackPlanHandle,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<GroupRow>, ApiError>;

    /// A page of one job's entries (never longer than `PLAN_ROW_PAGE_CAP`).
    async fn pack_entries(
        &self,
        plan: PackPlanHandle,
        group: GroupRef,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<EntryRow>, ApiError>;

    /// A page of the entries that are left out or have a problem, in plan order.
    async fn pack_problem_entries(
        &self,
        plan: PackPlanHandle,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<EntryRow>, ApiError>;

    /// The drawing of one entry of the plan: the editor's own layout drawing of the label, from the
    /// text the engine sampled for it (the first entries of each member only), with a masked text
    /// as a box showing the mask and every QR code, barcode, 2D code, table, date, counter and image
    /// as an outline with a word: a symbol is never drawn, so a key can never be in one. An entry
    /// that does not print, or is outside the sample, answers a reason. `draw_no` numbers the
    /// requests of the page: the host draws only the newest and answers [`DrawingAnswer::Stale`] to
    /// an older one. A read: it prints nothing, mints nothing and keeps nothing but the last
    /// picture, which `release_pack_plan` and leaving drop. The answer holds PNG bytes and sizes,
    /// never text.
    async fn entry_drawing(
        &self,
        plan: PackPlanHandle,
        entry_no: u32,
        draw_no: u64,
    ) -> Result<DrawingAnswer, ApiError>;

    /// Let go of the plan (Back, a new file, leaving). Safe twice.
    fn release_pack_plan(&self, plan: PackPlanHandle);

    /// Print now. The host asks the person in a window of the operating system, plans again under
    /// the person's origin, compares the result with what the check step showed and starts with a
    /// key made from the plan, so a second press returns the run that exists.
    async fn start_pack(
        &self,
        plan: PackPlanHandle,
        options: SendOptions,
    ) -> Result<SendOutcome, ApiError>;

    /// Print now a pack that asks for a key. The key goes in by move and is wiped when the call
    /// ends, whatever it ends with; the host asks the person in a window first, and asks once
    /// more when the printer's link is not encrypted. It is never kept by the host, returned,
    /// logged or part of any id, title or error.
    async fn start_pack_with_key(
        &self,
        plan: PackPlanHandle,
        options: SendOptions,
        key: SecretInput,
    ) -> Result<SendOutcome, ApiError>;

    /// Copy a pack (built in or saved) under a new name; the copy is a saved pack the person owns.
    /// A built-in pack is never changed.
    async fn duplicate_pack(&self, pack: PackRef, name: &str) -> Result<PackRef, ApiError>;

    /// A run's state and counts.
    async fn pack_run_status(&self, run: PackRunRef) -> Result<PackRunView, ApiError>;

    /// Pause, continue, stop or retry the failed labels of a run. Continue asks the person in a
    /// window of the operating system first; `None` means they did not confirm and nothing was
    /// changed.
    async fn pack_run_control(
        &self,
        run: PackRunRef,
        action: PackRunAction,
    ) -> Result<Option<PackRunView>, ApiError>;

    /// The pack runs that have not finished and that this session did not start (after a restart
    /// they come back paused), so the person can continue or stop them. Opening the pack flow asks.
    async fn recovered_runs(&self) -> Result<Vec<RecoveredRun>, ApiError>;
}
