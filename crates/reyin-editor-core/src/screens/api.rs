//! The two APIs the batch and automation screens talk to, and what crosses them.
//!
//! * [`BatchApi`] is in-process: the facade's data and batch features, called by the host.
//! * [`AutomationApi`] is the control API of the daemon (`reyind`), because flows run there.
//!
//! The screens hold a trait object, never a transport: the real adapters live in the desktop
//! host (`reyin-editor-ui`, feature `native-api`), and [`crate::screens::fakes`] has in-memory
//! ones for tests. This module is pure: it names no daemon, socket, token or tokio.
//! Each addition comes with a fake and a real implementation in the same change. The methods
//! are `capabilities` and `info`; the data file and template methods of the first two batch
//! steps; the mapping methods of the third; the printer list and the plan and its rows of the
//! fourth; and the start, the status and rows of a batch and its controls (the fifth).
//!
//! Rules every type here follows:
//!
//! * Text that came from outside is a [`DisplayText`]; a fixed sentence is a `&'static str`.
//! * An [`ApiError`] shows a fixed sentence per kind. Daemon text never reaches it: the
//!   optional `code` is a name from a short list, for a "Details" disclosure.
//! * A list is asked for with a [`PageRequest`] and comes back as a [`Page`] that is never
//!   longer than the request's cap.

use super::automation::answers::AnswerApi;
use super::automation::builder_api::BuilderApi;
use super::automation::connections::ConnectionsApi;
use super::automation::history::HistoryApi;
use super::automation::hub::HubApi;
use super::automation::import::ImportApi;
use super::automation::inbound::InboundApi;
use super::batch::data_step::{DataSummary, FileHint, PickedFile, ReadChoices, RowView};
use super::batch::map_step::{
    ColumnView, EditView, MappingDiff, MappingId, MappingSummary, MappingView, SaveOutcome,
};
use super::batch::preview_step::{
    DrawingAnswer, PlanRequest, PlanRow, PlanSummary, PrinterView, RowFilterView,
};
use super::batch::run_step::{
    BatchRef, FailedRowsOutcome, ResolveChoice, RunFilter, RunRow, RunStatus, StartOutcome,
};
use super::batch::template_step::{TemplateChoice, TemplateRanking};
use super::nav::RecentBatch;
use super::text::{DisplayText, display_text};
use async_trait::async_trait;

/// The most rows a control API list call returns (`limit` is `1..=100` on every list method
/// of the daemon; `bins/reyind/src/batch_methods.rs:260` for `batch.preview`).
pub const CONTROL_LIST_CAP: u32 = 100;

/// The most rows a page of the specification's row list may hold (`1..=1000`).
///
/// **Not the cap of the in-process service.** `BatchService::rows` refuses a limit above
/// [`SERVICE_ROW_CAP`] (`reyin::batch::MAX_ROW_PAGE`, 100) with `InvalidSpec`, so a page of 101 to 1000
/// asked of the service fails. Nothing on screen uses this constant for the service: the pages of
/// the preview are [`PLAN_ROW_PAGE_CAP`] and those of a running batch will be [`SERVICE_ROW_CAP`].
pub const ROW_PAGE_CAP: u32 = 1000;

/// The most rows `BatchService::rows` returns in one page (`reyin::batch::MAX_ROW_PAGE`). A test of
/// the desktop host (`service_row_cap_equals_the_services`) asserts the equality.
pub const SERVICE_ROW_CAP: u32 = 100;

/// The most rows one page of the preview's row list holds. The list on screen is virtual and the
/// host never copies the 100,000 rows of a plan into the view-model.
pub const PLAN_ROW_PAGE_CAP: u32 = 100;

/// The most rows one `data_rows` page holds: the list on screen is virtual, so no page is longer
/// than this, whatever the file size.
pub const DATA_PAGE_CAP: u32 = 100;

/// The most edits one `edit_mapping` call takes (the engine's `MAX_EDITS`; a test of the desktop
/// host checks the equality).
pub const MAX_MAPPING_EDITS: usize = 1024;

/// The longest feature, version or name text kept from a daemon reply, in characters.
pub const MAX_NAME_CHARS: usize = 64;

/// What went wrong, in a short list the screens can write a sentence for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApiErrorKind {
    /// The service or feature is not there (not built, switched off, too old).
    Unavailable,
    /// The service understood the request and refused it.
    Refused,
    /// The thing asked for does not exist (any more).
    NotFound,
    /// The service is busy; try again.
    Busy,
    /// A size or count limit was hit.
    Limit,
    /// The connection failed or timed out.
    Transport,
    /// The service refused this program's credentials.
    Permission,
    /// The call went out but its answer did not come back: it may or may not have been applied.
    /// Pressing the same button again is safe (the repeat carries the same key).
    UnknownOutcome,
}

impl ApiErrorKind {
    /// Every kind, for tests.
    pub const ALL: [Self; 8] = [
        Self::Unavailable,
        Self::Refused,
        Self::NotFound,
        Self::Busy,
        Self::Limit,
        Self::Transport,
        Self::Permission,
        Self::UnknownOutcome,
    ];

    /// The sentence shown for this kind. Plain words, no codes (UI plan, principle 2).
    #[must_use]
    pub const fn sentence(self) -> &'static str {
        match self {
            Self::Unavailable => "This feature is not available here.",
            Self::Refused => "Reyin could not do that. Nothing was changed.",
            Self::NotFound => "That item no longer exists.",
            Self::Busy => "Reyin is busy right now. Try again in a moment.",
            Self::Limit => "That is more than Reyin can handle in one go.",
            Self::Transport => "Reyin could not reach its background service.",
            Self::Permission => "Reyin's background service did not accept this request.",
            Self::UnknownOutcome => {
                "Reyin could not confirm that this worked. Press it again to repeat it safely."
            }
        }
    }
}

/// A failed call. The message is the fixed sentence of the kind; the optional code is for
/// the "Details" disclosure only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiError {
    /// What kind of failure.
    pub kind: ApiErrorKind,
    /// The fixed sentence for the kind.
    pub message: DisplayText,
    /// A short stable name (`"feature_off"`, `"not_on_this_platform"`, an error class), if any.
    pub code: Option<&'static str>,
    /// The `row_no` the failure is about, when the engine names one (a data file problem). It is
    /// a number, never file text.
    pub row_no: Option<u64>,
}

impl ApiError {
    /// The code for a feature the service does not offer (off, too old, or built without it).
    pub const CODE_FEATURE_OFF: &'static str = "feature_off";
    /// The code for a platform that has no way to reach the service.
    pub const CODE_NOT_ON_THIS_PLATFORM: &'static str = "not_on_this_platform";
    /// The code for a data file that is not the one that was read (size or time differs).
    pub const CODE_FILE_CHANGED: &'static str = "file_changed";
    /// The code for a build that has no native file dialog.
    pub const CODE_NO_DIALOG: &'static str = "no_dialog";

    /// The code of a native window the gate did not open: one was open or had just closed.
    pub const CODE_DIALOG_BUSY: &'static str = "dialog_busy";
    /// The one sentence for it. A hostile script can cause it, which stays a nuisance, so it says
    /// what to do and nothing was sent.
    pub const DIALOG_BUSY_SENTENCE: &'static str =
        "A window was just closed. Wait a moment and press again.";

    /// The error of a confirmation window that was refused by the gate (3 s after a window closed,
    /// file dialogs included), told apart from the person cancelling it. Nothing was sent.
    #[must_use]
    pub fn dialog_busy() -> Self {
        Self {
            kind: ApiErrorKind::Busy,
            message: DisplayText::fixed_sentence(Self::DIALOG_BUSY_SENTENCE),
            code: Some(Self::CODE_DIALOG_BUSY),
            row_no: None,
        }
    }

    /// An error of `kind` with its fixed sentence and no code.
    #[must_use]
    pub fn new(kind: ApiErrorKind) -> Self {
        Self {
            kind,
            message: DisplayText::fixed_sentence(kind.sentence()),
            code: None,
            row_no: None,
        }
    }

    /// The same error with the row number it is about (for the Details disclosure).
    #[must_use]
    pub fn with_row(mut self, row_no: u64) -> Self {
        self.row_no = Some(row_no);
        self
    }

    /// The same error with a code for the Details disclosure.
    #[must_use]
    pub fn with_code(mut self, code: &'static str) -> Self {
        self.code = Some(code);
        self
    }
}

/// A page request: how many items, never more than the cap of the list it is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PageRequest {
    limit: u32,
    cap: u32,
}

impl PageRequest {
    /// Ask for `limit` items from a list that holds at most `cap` per page. A limit of 0
    /// becomes 1 and a limit above the cap becomes the cap; a cap of 0 becomes 1.
    #[must_use]
    pub const fn new(limit: u32, cap: u32) -> Self {
        let cap = if cap == 0 { 1 } else { cap };
        let limit = if limit == 0 {
            1
        } else if limit > cap {
            cap
        } else {
            limit
        };
        Self { limit, cap }
    }

    /// A page of a control API list (`1..=`[`CONTROL_LIST_CAP`]).
    #[must_use]
    pub const fn control(limit: u32) -> Self {
        Self::new(limit, CONTROL_LIST_CAP)
    }

    /// A page of the specification's row list (`1..=`[`ROW_PAGE_CAP`]). The in-process service takes
    /// at most [`SERVICE_ROW_CAP`] (use [`PageRequest::plan_rows`] for the preview).
    #[must_use]
    pub const fn rows(limit: u32) -> Self {
        Self::new(limit, ROW_PAGE_CAP)
    }

    /// A page of the preview's rows (`1..=`[`PLAN_ROW_PAGE_CAP`]).
    #[must_use]
    pub const fn plan_rows(limit: u32) -> Self {
        Self::new(limit, PLAN_ROW_PAGE_CAP)
    }

    /// A page of the data file's rows on screen (`1..=`[`DATA_PAGE_CAP`]).
    #[must_use]
    pub const fn data(limit: u32) -> Self {
        Self::new(limit, DATA_PAGE_CAP)
    }

    /// The number of items to ask for.
    #[must_use]
    pub const fn limit(self) -> u32 {
        self.limit
    }

    /// The largest page this list allows.
    #[must_use]
    pub const fn cap(self) -> u32 {
        self.cap
    }
}

/// An opaque position in a list. It goes back to the service exactly as it came, so it is
/// not run through [`display_text`], and it has no `Display`: it is never shown.
#[derive(Clone, PartialEq, Eq)]
pub struct Cursor(String);

impl Cursor {
    /// Wrap a cursor the service returned.
    #[must_use]
    pub fn new(text: String) -> Self {
        Self(text)
    }

    /// The cursor, for the next request (host adapters only).
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Cursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Cursor(..)")
    }
}

/// One page of a list. It never holds more items than the request's limit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page<T> {
    items: Vec<T>,
    /// Where the next page starts, when there is one.
    pub next: Option<Cursor>,
    /// The whole count, when the service says it.
    pub total: Option<u64>,
}

impl<T> Page<T> {
    /// A page of `items` for `request`: anything beyond the request's limit is dropped.
    #[must_use]
    pub fn new(
        mut items: Vec<T>,
        request: PageRequest,
        next: Option<Cursor>,
        total: Option<u64>,
    ) -> Self {
        items.truncate(request.limit() as usize);
        Self { items, next, total }
    }

    /// The items.
    #[must_use]
    pub fn items(&self) -> &[T] {
        &self.items
    }
}

/// A data file the person chose in the operating system's open dialog.
///
/// It is an opaque number. The path stays in the host: a `FileHandle` has no path, no name and no
/// way to make one, and [`BatchApi::read_data`] takes a handle, never a path. Only the host's file
/// picker (`host/pick.rs`) and the fakes call [`FileHandle::issue`]; a scan test
/// (`file_handles_are_made_only_by_the_picker_and_fakes`) keeps it so. That is what stops a page
/// script, which can replay a drop for any path, from making the editor read a file the person
/// did not choose.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileHandle(u64);

impl FileHandle {
    /// Make a handle. Host picker and fakes only (scan test).
    #[must_use]
    pub const fn issue(id: u64) -> Self {
        Self(id)
    }

    /// The number, for the host's own table.
    #[must_use]
    pub const fn id(self) -> u64 {
        self.0
    }
}

/// A table the host read and holds in memory, one at a time. Opaque like [`FileHandle`]; only the
/// host's data store and the fakes call [`TableHandle::issue`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TableHandle(u64);

impl TableHandle {
    /// Make a handle. Host data store and fakes only (scan test).
    #[must_use]
    pub const fn issue(id: u64) -> Self {
        Self(id)
    }

    /// The number, for the host's own table.
    #[must_use]
    pub const fn id(self) -> u64 {
        self.0
    }
}

/// A plan the host made and holds: the rows it was made from stay in the host. Opaque like
/// [`TableHandle`]; only the host's preview store and the fakes call [`PlanHandle::issue`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PlanHandle(u64);

impl PlanHandle {
    /// Make a handle. Host preview store and fakes only.
    #[must_use]
    pub const fn issue(id: u64) -> Self {
        Self(id)
    }

    /// The number, for the host's own table.
    #[must_use]
    pub const fn id(self) -> u64 {
        self.0
    }
}

/// A printer of the list the preview offers. An opaque number the host gives a printer for the
/// session and never reuses (so a list that is made again, with printers added or gone, never makes
/// a choice name another printer): the printer's id never reaches a screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PrinterChoice(u32);

impl PrinterChoice {
    /// Make a choice. Host preview store and fakes only.
    #[must_use]
    pub const fn issue(number: u32) -> Self {
        Self(number)
    }

    /// The number, for the host's own table and for an element id.
    #[must_use]
    pub const fn index(self) -> u32 {
        self.0
    }
}

/// What `api.info` of the daemon says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiInfo {
    /// The control API version, for example `1.0`.
    pub api_version: DisplayText,
    /// The daemon's version.
    pub daemon_version: DisplayText,
    /// The features the daemon offers (`flow`, `hooks`, `batch`).
    pub features: Vec<DisplayText>,
}

impl ApiInfo {
    /// The most features kept.
    pub const MAX_FEATURES: usize = 32;

    /// Build from the raw reply texts; every text is cleaned and bounded.
    #[must_use]
    pub fn from_parts(api_version: &str, daemon_version: &str, features: &[&str]) -> Self {
        Self {
            api_version: display_text(api_version, 16),
            daemon_version: display_text(daemon_version, MAX_NAME_CHARS),
            features: features
                .iter()
                .take(Self::MAX_FEATURES)
                .map(|f| display_text(f, MAX_NAME_CHARS))
                .collect(),
        }
    }

    /// Whether the daemon offers `feature`.
    #[must_use]
    pub fn has_feature(&self, feature: &str) -> bool {
        self.features.iter().any(|f| f.as_str() == feature)
    }
}

/// What the in-process batch engine offers in this build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchCapabilities {
    /// The data file formats the build reads, as file extensions (`csv`, `tsv`, `json`, `ndjson`).
    pub formats: Vec<&'static str>,
}

/// The in-process batch engine, as the screens see it.
///
/// Steps 1 and 2: the person picks a data file in a native dialog, the host reads it,
/// and the screens page through its rows and rank the library's templates against it. No method
/// takes a path; the file is named by a [`FileHandle`] only the picker can make.
#[async_trait(?Send)]
pub trait BatchApi {
    /// What this build can read. No file is opened.
    async fn capabilities(&self) -> Result<BatchCapabilities, ApiError>;

    /// Ask the person for a data file in the operating system's open dialog. `hint` only sets
    /// where the dialog starts and the file name it offers (a dropped file's folder and name: the
    /// path came from the page and is not trusted). `Ok(None)` means the person cancelled and
    /// nothing was opened.
    async fn pick_file(&self, hint: Option<FileHint>) -> Result<Option<PickedFile>, ApiError>;

    /// Use the bundled sample data of a built-in template in place of a file ("Try with sample
    /// data"). `index` is a position in [`crate::library::sample_presets`]: the host resolves it
    /// itself and nothing else, so an index off the list is `NotFound`. The answer is read like a
    /// picked file: pass its handle to `read_data`. No path, dialog or disk is involved.
    async fn use_sample(&self, index: usize) -> Result<PickedFile, ApiError>;

    /// Detect the format, then read the picked file with `choices`; the host holds the table (one
    /// at a time: a new read releases the old one) and the summary describes it.
    async fn read_data(
        &self,
        file: FileHandle,
        choices: ReadChoices,
    ) -> Result<DataSummary, ApiError>;

    /// Stop a read that is running; it ends with the code `E-CANCELLED`. Safe when none runs.
    fn cancel_read(&self);

    /// A page of the held table's rows, starting at the `from_row`-th kept row (0-based). A page
    /// is never longer than [`DATA_PAGE_CAP`], whatever `page` asks for.
    async fn data_rows(
        &self,
        table: TableHandle,
        from_row: u64,
        page: PageRequest,
    ) -> Result<Page<RowView>, ApiError>;

    /// Is the file on disk still the one that was read (size and modified time)? An error with
    /// the code [`ApiError::CODE_FILE_CHANGED`] says it was saved again.
    async fn check_unchanged(&self, file: FileHandle) -> Result<(), ApiError>;

    /// Rank the editor library's templates against the held table, with the saved mappings that
    /// recognise it. Nothing is applied.
    async fn rank_templates(&self, table: TableHandle) -> Result<TemplateRanking, ApiError>;

    /// Let go of the held table (Back to a new file, leaving the workspace). Safe twice. The
    /// mapping made for it goes with it.
    fn release_data(&self, table: TableHandle);

    /// Step 3: propose a mapping of the held table to the variables of the chosen template. The
    /// host keeps the mapping and the proposal; the answer is display data. With a saved mapping
    /// the proposal starts from it (the screen has shown its differences first); without one
    /// nothing saved is applied. A secret variable is never proposed a column, and while a secret
    /// variable reads a column, no value of it and nothing derived from its values (a length, a
    /// kind, an example, a total) comes back from this call: the samples are masked and the column
    /// is named by its position.
    async fn propose_mapping(
        &self,
        table: TableHandle,
        template: TemplateChoice,
        saved: Option<MappingId>,
    ) -> Result<MappingView, ApiError>;

    /// Apply the person's edits to the mapping (at most [`MAX_MAPPING_EDITS`]); they add to the
    /// edits already made. Variables and columns are positions. A column the engine refuses for
    /// the variable's kind is not bound: the answer says so in `rejected`.
    async fn edit_mapping(&self, edits: &[EditView]) -> Result<MappingView, ApiError>;

    /// A page of the file's columns for the picker of `variable`, filtered host-side by `query`
    /// (a part of a name, ignoring capitals), starting at the `from`-th column that passes the
    /// filter (0-based). The samples of every column are masked when the
    /// variable is a secret, and always for a column a secret variable already reads. A page is
    /// never longer than [`DATA_PAGE_CAP`].
    async fn mapping_columns(
        &self,
        variable: usize,
        query: Option<String>,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<ColumnView>, ApiError>;

    /// The saved mappings ("Saved mappings", apart from the library). A file that cannot be read
    /// is one `Unreadable` row, never an error of the list. The list starts at the `from`-th entry.
    async fn list_mappings(
        &self,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<MappingSummary>, ApiError>;

    /// What applying the saved mapping would change in the mapping now. Nothing is applied.
    async fn mapping_diff(&self, id: MappingId) -> Result<MappingDiff, ApiError>;

    /// Apply the saved mapping (the person has seen its differences). Edits made before are
    /// dropped: the saved mapping is the new base.
    async fn apply_mapping(&self, id: MappingId) -> Result<MappingView, ApiError>;

    /// Save the mapping now under `name` in the saved mappings. A saved mapping holds column
    /// names and settings only, never a value of the file or a secret. With the name of an
    /// existing one nothing is written and the answer is `WouldReplace`; a second call with
    /// `replace` set replaces it.
    async fn save_mapping(&self, name: String, replace: bool) -> Result<SaveOutcome, ApiError>;

    /// Step 4: the printers Reyin knows (the page is never longer than [`PLAN_ROW_PAGE_CAP`]). With
    /// `look` the host first looks for printers on the computer (USB and network); it takes a few
    /// seconds. When the background service holds the data directory the answer is `Busy` with the
    /// code `data_dir_locked` and nothing else works until it lets go (check again).
    async fn list_printers(
        &self,
        look: bool,
        page: PageRequest,
    ) -> Result<Page<PrinterView>, ApiError>;

    /// Step 4: plan the batch of the held table with the committed mapping. Asynchronous: the answer
    /// comes when the plan is done, and [`BatchApi::cancel_plan`] ends it with the code `E-CANCELLED`.
    /// The plan is made under the unattended origin: it prints nothing and mints no authority. The
    /// host keeps the rows behind the handle (one plan at a time: a new one releases the old); the
    /// summary is counts and sentences. A plan that is blocked by the printer gate still answers,
    /// with the data layer's findings and `checked` false.
    async fn plan(&self, request: PlanRequest) -> Result<PlanSummary, ApiError>;

    /// Stop a plan that is running. Safe when none runs.
    fn cancel_plan(&self);

    /// A page of the plan's rows under `filter`, starting at the `from`-th row of that filter
    /// (0-based). A page is never longer than [`PLAN_ROW_PAGE_CAP`]. A row of a page carries its
    /// title and problems but no texts ([`BatchApi::row_detail`] has them).
    async fn plan_rows(
        &self,
        plan: PlanHandle,
        filter: RowFilterView,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<PlanRow>, ApiError>;

    /// The text of every variable of one row, with the row's problems. A withheld value (a secret,
    /// or a variable that reads a column a secret variable reads) is masked and carries no text.
    async fn row_detail(&self, plan: PlanHandle, row_no: u64) -> Result<PlanRow, ApiError>;

    /// The drawing of one row of the plan: the editor's own render of the label, from the same values
    /// the text table shows, with every masked value and every symbol that reads one hidden. Only a
    /// row that has a record is drawn (a ready or attention row, or one the printer checks have not
    /// reached); another row answers a reason. `draw_no` numbers the requests of the page: the host
    /// draws only the newest and answers [`DrawingAnswer::Stale`] to an older one. A read: it prints
    /// nothing, mints nothing and keeps nothing but the last picture, which `release_plan`,
    /// `release_engine` and a new mapping drop. The answer holds PNG bytes and sizes, never text.
    async fn row_drawing(
        &self,
        plan: PlanHandle,
        row_no: u64,
        draw_no: u64,
    ) -> Result<DrawingAnswer, ApiError>;

    /// Let go of the plan and the rows it holds (a new plan, Back). Safe twice. The engine stays up,
    /// so a new plan does not build it again.
    fn release_plan(&self, plan: PlanHandle);

    /// Leave step 4 (Back, another step, leaving the workspace): stop a plan that is running, let go
    /// of the plan and shut the engine down, so the data folder's lock is free for the background
    /// service while no batch needs it (a batch that has not finished keeps the engine up). The next plan builds the engine again. Safe twice.
    fn release_engine(&self);

    /// The application ends: stop the engine whatever is running (a running batch is left paused).
    fn shutdown(&self) {
        self.release_engine();
    }

    /// Step 5: print the plan. The host asks the person in a window of the operating system, plans
    /// again under the person's origin, compares the result with what step 4 showed (the data and
    /// mapping hashes too, not only the counts) and starts with a key derived from the plan, so a
    /// second press returns the batch that already exists (`created` false). A printer that has not
    /// passed the hostile-value test set answers `Checked` first: that plan was the first real check
    /// of its rows, and a second call, after the person has seen the result, starts it. `Declined`
    /// means nothing was minted and nothing was started.
    async fn start_batch(&self, plan: PlanHandle) -> Result<StartOutcome, ApiError>;

    /// A batch's status, read from its journal.
    async fn batch_status(&self, batch: BatchRef) -> Result<RunStatus, ApiError>;

    /// A page of a batch's rows under `filter`, from the row number `from_row` on. A page is never
    /// longer than [`SERVICE_ROW_CAP`].
    async fn batch_rows(
        &self,
        batch: BatchRef,
        filter: RunFilter,
        from_row: u64,
        page: PageRequest,
    ) -> Result<Page<RunRow>, ApiError>;

    /// Pause a batch (a batch of the editor's own engine).
    async fn pause_batch(&self, batch: BatchRef) -> Result<RunStatus, ApiError>;

    /// Continue a paused batch (a batch of the editor's own engine).
    async fn resume_batch(&self, batch: BatchRef) -> Result<RunStatus, ApiError>;

    /// Stop a batch. Labels already sent are not taken back.
    async fn cancel_batch(&self, batch: BatchRef) -> Result<RunStatus, ApiError>;

    /// Put the failed rows into new chunks (never an unknown one: that can print a label twice). A
    /// batch of the editor's own engine only. Runs on a host rebuilt unattended, so a printer
    /// without the hostile-value gate refuses it.
    async fn retry_batch(&self, batch: BatchRef) -> Result<RunStatus, ApiError>;

    /// The person's choice after an interrupted run. A label can print twice, so the host asks
    /// the person in a window of the operating system first; `None` means they did not confirm and
    /// nothing was changed.
    async fn resolve_batch(
        &self,
        batch: BatchRef,
        choice: ResolveChoice,
    ) -> Result<Option<RunStatus>, ApiError>;

    /// Start a batch that waits for its Start (a flow's batch). The host asks the person in a window
    /// of the operating system first; `None` means they did not confirm and nothing was changed.
    async fn release_batch(&self, batch: BatchRef) -> Result<Option<RunStatus>, ApiError>;

    /// The batches that have not finished, and those this session finished (at most the page, never
    /// more than [`crate::screens::batch::run_step::MAX_RECENT`] are shown). Without `look` the
    /// host answers from memory and from an engine that is already up, so the menu never takes the
    /// data folder; with `look` it opens the journal when it has to (the list of recent batches in
    /// the workspace), and lets go again when nothing is unfinished.
    async fn list_recent(
        &self,
        look: bool,
        page: PageRequest,
    ) -> Result<Page<RecentBatch>, ApiError>;

    /// Save the failed rows as a file: the person chooses where in the operating system's save
    /// dialog. The file holds row numbers, lines and fixed sentences, never a value of the data.
    async fn save_failed_rows(&self, batch: BatchRef) -> Result<FailedRowsOutcome, ApiError>;
}

/// The daemon's control API, as the screens see it. One supertrait per area (one line each, added
/// by the package that builds the area): [`HubApi`] is the flow list, pause and quarantine;
/// [`BuilderApi`] is the flow builder's get, validate and put; [`ConnectionsApi`] is one connection
/// in detail (a read); [`InboundApi`] is a connection's delivery log (a read); [`HistoryApi`] is a
/// flow's runs and one run in detail (reads) and the dry run (the one call that starts a run, and it
/// prints and sends nothing).
#[async_trait(?Send)]
pub trait AutomationApi:
    HubApi + BuilderApi + ConnectionsApi + InboundApi + HistoryApi + AnswerApi + ImportApi
{
    /// `api.info`: is the daemon there, and which features does it offer.
    async fn info(&self) -> Result<ApiInfo, ApiError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_request_clamps_to_cap() {
        for cap in [CONTROL_LIST_CAP, ROW_PAGE_CAP] {
            assert_eq!(PageRequest::new(0, cap).limit(), 1);
            assert_eq!(PageRequest::new(1, cap).limit(), 1);
            assert_eq!(PageRequest::new(cap, cap).limit(), cap);
            assert_eq!(PageRequest::new(cap + 1, cap).limit(), cap);
            assert_eq!(PageRequest::new(u32::MAX, cap).limit(), cap);
            assert_eq!(PageRequest::new(u32::MAX, cap).cap(), cap);
        }
        assert_eq!(PageRequest::control(u32::MAX).limit(), 100);
        assert_eq!(PageRequest::rows(u32::MAX).limit(), 1000);
        // A cap of zero cannot make an empty-only list.
        assert_eq!(PageRequest::new(5, 0).limit(), 1);
    }

    #[test]
    fn a_page_never_holds_more_than_its_request() {
        let request = PageRequest::control(3);
        let page = Page::new((0..50).collect::<Vec<_>>(), request, None, Some(50));
        assert_eq!(page.items(), [0, 1, 2]);
        assert_eq!(page.total, Some(50));
        assert!(
            format!("{:?}", Cursor::new("secret-looking".into()))
                .find("secret")
                .is_none()
        );
    }

    #[test]
    fn api_error_has_fixed_message_and_no_daemon_text() {
        for kind in ApiErrorKind::ALL {
            let error = ApiError::new(kind);
            assert_eq!(error.message.as_str(), kind.sentence());
            assert!(!error.message.is_empty());
            // Plain words: no codes, no markup.
            assert!(!error.message.as_str().contains(['<', '>', '{', '&']));
            assert_eq!(error.code, None);
        }
        // Text from a daemon reply goes through display_text and keeps no markup power.
        let info = ApiInfo::from_parts(
            "1.0\u{202E}",
            "<img src=x onerror=alert(1)>\n\u{0}",
            &["flow", "<script>"],
        );
        assert_eq!(info.api_version.as_str(), "1.0");
        assert_eq!(
            info.daemon_version.as_str(),
            "<img src=x onerror=alert(1)> "
        );
        assert!(info.has_feature("flow"));
        assert!(!info.has_feature("hooks"));
        // Unbounded input is bounded.
        let many: Vec<&str> = std::iter::repeat_n("f", 500).collect();
        assert_eq!(
            ApiInfo::from_parts("1", "x", &many).features.len(),
            ApiInfo::MAX_FEATURES
        );
    }

    #[test]
    fn file_handle_has_no_public_path() {
        // A handle is one number: it cannot hold a path or a name.
        assert_eq!(
            std::mem::size_of::<FileHandle>(),
            std::mem::size_of::<u64>()
        );
        assert_eq!(
            std::mem::size_of::<TableHandle>(),
            std::mem::size_of::<u64>()
        );
        // Its definition names no path or string type, and `read_data` takes no path.
        let source = include_str!("api.rs");
        let code = source.split("#[cfg(test)]").next().unwrap_or("");
        for needle in ["pub struct FileHandle(", "pub struct TableHandle("] {
            let at = code.find(needle).expect("the definition");
            let line = code[at..].lines().next().unwrap_or("");
            assert!(
                line.contains("(u64);") && !line.contains("Path") && !line.contains("String"),
                "{line}"
            );
        }
        let at = code.find("async fn read_data(").expect("read_data");
        let signature = &code[at..at + code[at..].find(';').expect("end of signature")];
        assert!(
            !signature.contains("Path") && !signature.contains("str"),
            "{signature}"
        );
        // Nothing but a number comes out of a handle, and nothing turns a number into a path here.
        let impl_at = code.find("impl FileHandle").expect("impl");
        let impl_end = code[impl_at..]
            .find("/// A table the host read")
            .expect("next item");
        assert!(!code[impl_at..impl_at + impl_end].contains("Path"));
    }
}
