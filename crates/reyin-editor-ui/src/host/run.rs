//! Step 5 in the host: the batches of the editor's own engine and the batches of the background
//! service, as the screens see them ([`BatchRef`]).
//!
//! * **Local batches** run in the editor's engine ([`super::engine`]). A batch is named by a number
//!   this file hands out (`BatchRef::Local`) and the journal id stays here. The status and the rows
//!   are read from the journal, which holds no cell value. A batch that has not finished **pins** the
//!   engine ([`Engine::pin`]) so leaving step 4 does not shut a printing batch down; the pin goes when
//!   a read shows the batch finished, and the engine itself when the application ends.
//! * **Flow batches** belong to the background service. They are looked at, started (released) and
//!   stopped through the control API (`control/batch.rs`, behind [`DaemonBatches`]); the editor's own
//!   engine cannot open the journal while the service runs (by design).
//! * **Calls that need a person.** `resolve_interrupted` can print a label twice and `release` starts
//!   a batch a flow made, so each asks the native window first ([`ConfirmKind::ResolveBatch`],
//!   [`ConfirmKind::ReleaseBatch`]); the proof is [`origin::HostConfirmed`], which only the mint
//!   point can make, and the function that changes anything takes it as an argument. `pause`,
//!   `resume`, `cancel` and `retry` need no window: page script can fire them (BA-23, listed in
//!   [`UNCONFIRMED_BATCH_CALLS`]).
//! * **A retry runs unattended.** The service rebuilds the host of a retry from the journal, so on a
//!   printer without the hostile-value gate it is refused; the screen says so in plain words.
//! * **Nothing here prints a value.** A row is a number, a line, a state and a fixed sentence by the
//!   journal's error code; a title and a printer name go through `display_text`.

use super::confirm::{ConfirmKind, ConfirmPort, ConfirmSummary, Operation};
use super::engine::Engine;
use super::origin::{self, HostConfirmed};
use async_trait::async_trait;
use reyin::batch::{
    BatchId, BatchPauseReason, BatchRecord, BatchRowRecord, BatchStatus, RetryOptions, RetryScope,
    RowFilter,
};
use reyin::blocking::BlockingBatchService;
use reyin_editor_core::screens::batch::run_step::{
    BatchRef, FailedRowsOutcome, MAX_RECENT, PauseKind, ResolveChoice, RunCounts, RunFilter,
    RunPhase, RunRow, RunStatus, failed_rows_file,
};
use reyin_editor_core::screens::{
    ApiError, ApiErrorKind, Cursor, DisplayText, Page, PageRequest, RecentBatch, display_text,
};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The code of a window's batch that changed while the window was up.
const CODE_CHANGED: &str = "changed";

/// The state-changing calls of step 5 that need no native window (BA-23). Page script can fire the
/// handler of each. `tests/unconfirmed_calls.rs` checks that this list and [`ASKED_BATCH_CALLS`] are
/// exactly the state-changing calls of the batch service in this file.
pub const UNCONFIRMED_BATCH_CALLS: &[&str] = &[
    // Stops sending; labels already sent stay sent. Nothing is lost, and Continue undoes it.
    "pause",
    // Continues a paused batch. A restart is never resumed by itself: a person presses it, and a
    // script can too. It sends only labels that were never confirmed (a doubtful one needs resolve).
    "resume", // Stops the batch for good. A script can end a run the person wanted.
    "cancel",
    // Puts the failed rows into new chunks; runs unattended and is refused on a printer without
    // the hostile-value gate. A script can print the failed rows again.
    "retry",
];

/// The calls of step 5 the host asks the person about in a native window, by service method. Each
/// takes an [`origin::HostConfirmed`] as an argument.
pub const ASKED_BATCH_CALLS: &[&str] = &["resolve_interrupted", "release"];

/// The most rows of the journal one request looks through when it has to filter on the host (the
/// facade does not take a row-state filter without naming the core's types), so a long batch with
/// a few failures never makes one request walk the whole journal: the page then ends early and says
/// there is more.
const SCAN_PAGES: usize = 20;

/// The most failed rows one saved file holds.
const MAX_SAVED_ROWS: usize = 100_000;

/// The target of a window about a batch: where the host keeps it and its number, so an answer for one
/// batch is never spent on another (`daemon:3` and `local:3` are two batches).
pub(super) fn batch_target(batch: BatchRef) -> String {
    match batch {
        BatchRef::Daemon(n) => format!("daemon:{n}"),
        BatchRef::Local(n) => format!("local:{n}"),
    }
}

/// The name a flow's batch has: the daemon keeps no title.
pub const DAEMON_TITLE: &str = "Batch from a flow";

/// The control API's batch calls (the background service's batches), behind a trait so this file
/// names no control client: `control/batch.rs` is the implementation.
#[async_trait(?Send)]
pub trait DaemonBatches {
    /// The unfinished batches of the service.
    /// The unfinished batches, and whether the list was cut (more than the screen can hold).
    async fn list(&self, page: PageRequest) -> Result<(Vec<RecentBatch>, bool), ApiError>;
    /// One batch's status.
    async fn status(&self, number: u64) -> Result<RunStatus, ApiError>;
    /// A page of one batch's rows.
    async fn result_rows(
        &self,
        number: u64,
        filter: RunFilter,
        from_row: u64,
        page: PageRequest,
    ) -> Result<Page<RunRow>, ApiError>;
    /// Start a batch that waits (the proof says the person confirmed in a native window).
    async fn release(&self, number: u64, proof: HostConfirmed) -> Result<(), ApiError>;
    /// Stop a batch.
    async fn cancel(&self, number: u64) -> Result<(), ApiError>;
}

/// No background service to ask (tests of the local side, and builds without one).
#[derive(Debug, Default)]
pub struct NoDaemon;

#[async_trait(?Send)]
impl DaemonBatches for NoDaemon {
    async fn list(&self, _page: PageRequest) -> Result<(Vec<RecentBatch>, bool), ApiError> {
        Ok((Vec::new(), false))
    }
    async fn status(&self, _number: u64) -> Result<RunStatus, ApiError> {
        Err(ApiError::new(ApiErrorKind::NotFound))
    }
    async fn result_rows(
        &self,
        _number: u64,
        _filter: RunFilter,
        _from_row: u64,
        _page: PageRequest,
    ) -> Result<Page<RunRow>, ApiError> {
        Err(ApiError::new(ApiErrorKind::NotFound))
    }
    async fn release(&self, _number: u64, _proof: HostConfirmed) -> Result<(), ApiError> {
        Err(ApiError::new(ApiErrorKind::NotFound))
    }
    async fn cancel(&self, _number: u64) -> Result<(), ApiError> {
        Err(ApiError::new(ApiErrorKind::NotFound))
    }
}

/// Where a file of failed rows is written: the operating system's save window.
#[async_trait(?Send)]
pub trait FailedRowsSaver {
    /// Ask the person where to save `text`. `Ok(false)` means they closed the window.
    ///
    /// # Errors
    /// An [`ApiError`] when there is no window or the file could not be written.
    async fn save(&self, file_name: &str, text: String) -> Result<bool, ApiError>;
}

/// The save window of the desktop build.
#[cfg(feature = "desktop")]
#[derive(Debug, Default)]
pub struct NativeSaver;

#[cfg(feature = "desktop")]
#[async_trait(?Send)]
impl FailedRowsSaver for NativeSaver {
    async fn save(&self, file_name: &str, text: String) -> Result<bool, ApiError> {
        let chosen = rfd::AsyncFileDialog::new()
            .set_title("Save the failed rows")
            .set_file_name(file_name)
            .add_filter("Comma separated values", &["csv"])
            .save_file()
            .await;
        match chosen {
            None => Ok(false),
            Some(file) => file
                .write(text.as_bytes())
                .await
                .map(|()| true)
                .map_err(|_| ApiError::new(ApiErrorKind::Refused).with_code("not_saved")),
        }
    }
}

/// A build without a save window.
#[derive(Debug, Default)]
pub struct NoSaver;

#[async_trait(?Send)]
impl FailedRowsSaver for NoSaver {
    async fn save(&self, _file_name: &str, _text: String) -> Result<bool, ApiError> {
        Err(ApiError::new(ApiErrorKind::Unavailable).with_code(ApiError::CODE_NO_DIALOG))
    }
}

/// The saver the build has.
#[must_use]
pub fn default_saver() -> Rc<dyn FailedRowsSaver> {
    #[cfg(feature = "desktop")]
    {
        Rc::new(NativeSaver)
    }
    #[cfg(not(feature = "desktop"))]
    {
        Rc::new(NoSaver)
    }
}

/// A local batch this session knows.
struct Entry {
    no: u64,
    id: BatchId,
    title: DisplayText,
    printer: Option<DisplayText>,
    /// The engine is pinned for this batch until a read shows it finished.
    pinned: bool,
    /// Where the batch stood at the last read, and its failed and unknown rows: what the list of
    /// recent batches says while the engine is down.
    last: (RunPhase, u64),
}

/// The batches of the host.
pub struct RunHost {
    engine: Rc<Engine>,
    port: RefCell<Rc<dyn ConfirmPort>>,
    saver: RefCell<Rc<dyn FailedRowsSaver>>,
    daemon: RefCell<Rc<dyn DaemonBatches>>,
    entries: RefCell<Vec<Entry>>,
    next: Cell<u64>,
}

/// An error of the engine as the screens get it.
fn map_run_error(error: &reyin::Error) -> ApiError {
    use reyin::ErrorCode as C;
    match error.code {
        C::ETransportBusy => ApiError::new(ApiErrorKind::Busy).with_code("transport_busy"),
        C::EBatchNotFound => ApiError::new(ApiErrorKind::NotFound),
        C::EBatchState => ApiError::new(ApiErrorKind::Refused).with_code("batch_state"),
        // A refusal of the batch layer on policy (an option or a driver it does not allow).
        C::EUnsupportedOption => ApiError::new(ApiErrorKind::Refused).with_code("refused_option"),
        _ => ApiError::new(ApiErrorKind::Refused).with_code("run_failed"),
    }
}

/// The slug and doubtful labels of a stored pause reason (JSON). A reason that cannot be read is
/// reported as such (an unknown slug), never guessed.
fn pause_of(text: &str) -> (&'static str, Option<(u32, u32)>) {
    use reyin::PauseReason as P;
    let Ok(reason) = serde_json::from_str::<BatchPauseReason>(text) else {
        return ("unreadable", None);
    };
    match reason {
        BatchPauseReason::User => ("user", None),
        BatchPauseReason::Error => ("error", None),
        BatchPauseReason::Restart => ("restart", None),
        BatchPauseReason::Shutdown => ("shutdown", None),
        BatchPauseReason::Printer { reason } => match reason {
            P::Printer { .. } => ("printer", None),
            P::Offline => ("offline", None),
            P::HostRestarted => ("restart", None),
            P::NeedsUser {
                doubtful_from,
                doubtful_to,
            } => ("needs-person", Some((doubtful_from, doubtful_to))),
            P::SecretsNotRetained => ("secrets-not-kept", None),
            P::Expired => ("expired", None),
            P::UserHold => ("held", None),
            _ => ("other", None),
        },
        _ => ("other", None),
    }
}

fn counts_of(record: &BatchRecord) -> RunCounts {
    let c = &record.counts;
    RunCounts {
        pending: u64::from(c.pending),
        queued: u64::from(c.queued),
        printing: u64::from(c.printing),
        printed: u64::from(c.printed),
        failed: u64::from(c.failed),
        skipped: u64::from(c.skipped),
        interrupted: u64::from(c.interrupted),
    }
}

/// A journal status as the screens get it.
fn status_of(batch: BatchRef, printer: Option<&DisplayText>, status: &BatchStatus) -> RunStatus {
    let record = &status.record;
    let phase = RunPhase::from_name(record.state.as_str());
    let (pause, doubtful) = match (&phase, record.pause_reason.as_deref()) {
        (RunPhase::Paused, Some(text)) => {
            let (slug, doubtful) = pause_of(text);
            (Some(PauseKind::from_slug(slug)), doubtful)
        }
        (RunPhase::Paused, None) => (Some(PauseKind::from_slug("unreadable")), None),
        _ => (None, None),
    };
    RunStatus {
        batch,
        title: display_text(&record.title, 80),
        printer: printer.cloned(),
        phase,
        pause,
        counts: counts_of(record),
        rows: u64::from(record.row_total),
        labels: record.label_total,
        seq: status.seq,
        resumable: record.resumable,
        secret_present: record.contains_secrets,
        doubtful,
        error_code: record.error_code.map(|c| display_text(c.as_str(), 40)),
    }
}

fn row_of(row: &BatchRowRecord) -> RunRow {
    RunRow::from_journal(
        u64::from(row.row_no),
        row.source_line,
        row.state.as_str(),
        row.error_code.map(|c| c.as_str()),
        row.skip_reason.as_deref(),
    )
}

/// Whether a row shows in the failures list.
fn is_failure(row: &RunRow) -> bool {
    matches!(
        row.state,
        reyin_editor_core::screens::batch::run_step::RunRowState::Failed
            | reyin_editor_core::screens::batch::run_step::RunRowState::Unknown
    )
}

/// Rows from `from` on that pass `filter`, at most `want`, looking through at most `SCAN_PAGES`
/// pages of the journal. The second value is the row number to go on from when there may be more.
fn scan_rows(
    service: &BlockingBatchService,
    id: &BatchId,
    filter: RunFilter,
    from: u64,
    want: usize,
) -> Result<(Vec<RunRow>, Option<u64>), reyin::Error> {
    let page = reyin::batch::MAX_ROW_PAGE;
    let mut found: Vec<RunRow> = Vec::new();
    let mut at = from;
    for _ in 0..SCAN_PAGES {
        let Ok(start) = u32::try_from(at) else {
            return Ok((found, None));
        };
        // `RowFilter` is built from its default and then set (it has no constructor).
        #[allow(clippy::field_reassign_with_default)]
        let query = {
            let mut query = RowFilter::default();
            query.from_row = (start > 0).then_some(start);
            query.limit = page;
            query
        };
        // The journal's rows of a batch (numbers, states and codes), not a column of a table.
        let rows = BlockingBatchService::rows(service, id, query)?;
        let count = rows.len();
        for record in &rows {
            let row = row_of(record);
            at = row.row_no + 1;
            if filter == RunFilter::All || is_failure(&row) {
                if found.len() == want {
                    // One more than asked for: there is a next page, and it starts here.
                    return Ok((found, Some(row.row_no)));
                }
                found.push(row);
            }
        }
        if count < page as usize {
            return Ok((found, None));
        }
    }
    Ok((found, Some(at)))
}

impl RunHost {
    /// The batches of `engine`, asking `port` for the two calls that need a person.
    #[must_use]
    pub fn new(
        engine: Rc<Engine>,
        port: Rc<dyn ConfirmPort>,
        saver: Rc<dyn FailedRowsSaver>,
        daemon: Rc<dyn DaemonBatches>,
    ) -> Self {
        Self {
            engine,
            port: RefCell::new(port),
            saver: RefCell::new(saver),
            daemon: RefCell::new(daemon),
            entries: RefCell::new(Vec::new()),
            next: Cell::new(1),
        }
    }

    /// Ask another port, save through another saver and read another service (the batches this
    /// session knows are kept).
    pub fn set_ports(
        &self,
        port: Rc<dyn ConfirmPort>,
        saver: Rc<dyn FailedRowsSaver>,
        daemon: Rc<dyn DaemonBatches>,
    ) {
        *self.port.borrow_mut() = port;
        *self.saver.borrow_mut() = saver;
        *self.daemon.borrow_mut() = daemon;
    }

    fn daemon(&self) -> Rc<dyn DaemonBatches> {
        Rc::clone(&self.daemon.borrow())
    }

    fn port(&self) -> Rc<dyn ConfirmPort> {
        Rc::clone(&self.port.borrow())
    }

    /// Know a local batch: the number a screen names it by. A batch already known keeps its number.
    /// `unfinished` pins the engine until a read shows the batch finished.
    pub fn register(
        &self,
        id: &BatchId,
        title: &DisplayText,
        printer: Option<&str>,
        unfinished: bool,
    ) -> u64 {
        let mut entries = self.entries.borrow_mut();
        if let Some(entry) = entries.iter().find(|e| e.id == *id) {
            return entry.no;
        }
        let no = self.next.get();
        self.next.set(no + 1);
        if unfinished {
            self.engine.pin();
        }
        entries.push(Entry {
            no,
            id: id.clone(),
            title: title.clone(),
            printer: printer.map(|p| display_text(p, 80)),
            pinned: unfinished,
            last: (RunPhase::Running, 0),
        });
        no
    }

    fn entry(&self, no: u64) -> Result<(BatchId, Option<DisplayText>), ApiError> {
        self.entries
            .borrow()
            .iter()
            .find(|e| e.no == no)
            .map(|e| (e.id.clone(), e.printer.clone()))
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))
    }

    /// A read of the batch: remember where it stands, and when it is finished its pin on the engine
    /// goes.
    fn settle(&self, no: u64, view: &RunStatus) {
        if let Some(entry) = self.entries.borrow_mut().iter_mut().find(|e| e.no == no) {
            entry.last = (view.phase, view.counts.failed + view.counts.interrupted);
            if view.phase.is_finished() && entry.pinned {
                entry.pinned = false;
                self.engine.unpin();
            }
        }
    }

    /// The batch is about to run (continue, retry, the choice, start): the engine stays up for it
    /// until a read shows it finished, whether this session started it or found it paused.
    fn activate(&self, no: u64) {
        if let Some(entry) = self.entries.borrow_mut().iter_mut().find(|e| e.no == no)
            && !entry.pinned
        {
            entry.pinned = true;
            self.engine.pin();
        }
    }

    /// Run `f` on the batch service, on a blocking thread.
    async fn on_service<T: Send + 'static>(
        &self,
        f: impl FnOnce(&BlockingBatchService) -> Result<T, reyin::Error> + Send + 'static,
    ) -> Result<T, ApiError> {
        let running = self.engine.get().await?;
        tokio::task::spawn_blocking(move || f(running.service()))
            .await
            .map_err(|_| ApiError::new(ApiErrorKind::Unavailable))?
            .map_err(|e| map_run_error(&e))
    }

    /// One batch's status.
    ///
    /// # Errors
    /// `NotFound` for a batch this session does not know; `Busy` with `data_dir_locked` when the
    /// background service holds the data folder.
    pub async fn status(&self, batch: BatchRef) -> Result<RunStatus, ApiError> {
        match batch {
            BatchRef::Daemon(n) => self.daemon().status(n).await,
            BatchRef::Local(no) => {
                let (id, printer) = self.entry(no)?;
                let status = self.on_service(move |s| s.status(&id)).await?;
                let view = status_of(batch, printer.as_ref(), &status);
                self.settle(no, &view);
                Ok(view)
            }
        }
    }

    /// A page of rows.
    ///
    /// # Errors
    /// As [`RunHost::status`].
    pub async fn result_rows(
        &self,
        batch: BatchRef,
        filter: RunFilter,
        from_row: u64,
        page: PageRequest,
    ) -> Result<Page<RunRow>, ApiError> {
        let request = PageRequest::new(page.limit(), reyin_editor_core::screens::SERVICE_ROW_CAP);
        match batch {
            BatchRef::Daemon(n) => {
                self.daemon()
                    .result_rows(n, filter, from_row, request)
                    .await
            }
            BatchRef::Local(no) => {
                let (id, _) = self.entry(no)?;
                let want = request.limit() as usize;
                let (rows, next) = self
                    .on_service(move |s| scan_rows(s, &id, filter, from_row, want))
                    .await?;
                Ok(Page::new(
                    rows,
                    request,
                    next.map(|n| Cursor::new(n.to_string())),
                    None,
                ))
            }
        }
    }

    fn local(batch: BatchRef) -> Result<u64, ApiError> {
        match batch {
            BatchRef::Local(no) => Ok(no),
            // A flow's batch is the service's: only look, start and stop it from here.
            BatchRef::Daemon(_) => {
                Err(ApiError::new(ApiErrorKind::Refused).with_code("daemon_batch"))
            }
        }
    }

    /// Pause (BA-23: unconfirmed).
    ///
    /// # Errors
    /// As [`RunHost::status`]; a flow's batch is refused.
    pub async fn pause(&self, batch: BatchRef) -> Result<RunStatus, ApiError> {
        let (id, _) = self.entry(Self::local(batch)?)?;
        self.on_service({
            let id = id.clone();
            move |s| s.pause(&id).map(|_| ())
        })
        .await?;
        self.status(batch).await
    }

    /// Continue (BA-23: unconfirmed).
    ///
    /// # Errors
    /// As [`RunHost::pause`].
    pub async fn resume(&self, batch: BatchRef) -> Result<RunStatus, ApiError> {
        let no = Self::local(batch)?;
        let (id, _) = self.entry(no)?;
        self.activate(no);
        self.on_service(move |s| s.resume(&id).map(|_| ())).await?;
        self.status(batch).await
    }

    /// Stop, for a local batch (BA-23: unconfirmed) or a flow's.
    ///
    /// # Errors
    /// As [`RunHost::status`].
    pub async fn cancel(&self, batch: BatchRef) -> Result<RunStatus, ApiError> {
        if let BatchRef::Daemon(n) = batch {
            self.daemon().cancel(n).await?;
            return self.status(batch).await;
        }
        let (id, _) = self.entry(Self::local(batch)?)?;
        self.on_service(move |s| s.cancel(&id).map(|_| ())).await?;
        self.status(batch).await
    }

    /// Retry the failed rows (BA-23: unconfirmed). The service runs it on a host rebuilt unattended,
    /// so a printer without the hostile-value gate refuses it: the answer is then `retry_refused`.
    ///
    /// # Errors
    /// As [`RunHost::pause`]; `retry_refused` when the service refuses the retry.
    pub async fn retry(&self, batch: BatchRef) -> Result<RunStatus, ApiError> {
        let no = Self::local(batch)?;
        let (id, _) = self.entry(no)?;
        self.activate(no);
        let done = self
            .on_service(move |s| {
                s.retry(&id, RetryOptions::with_scope(RetryScope::Failed))
                    .map(|_| ())
            })
            .await;
        match done {
            Ok(()) => self.status(batch).await,
            // Only the batch layer's own refusal (the retry runs unattended, and an ungated printer
            // is not allowed): any other failure keeps its own sentence.
            Err(e) if e.kind == ApiErrorKind::Refused && e.code == Some("refused_option") => {
                Err(ApiError::new(ApiErrorKind::Refused).with_code("retry_refused"))
            }
            Err(e) => Err(e),
        }
    }

    /// The person's choice after an interrupted run: asks the native window first.
    ///
    /// # Errors
    /// As [`RunHost::pause`].
    pub async fn resolve(
        &self,
        batch: BatchRef,
        choice: ResolveChoice,
    ) -> Result<Option<RunStatus>, ApiError> {
        let no = Self::local(batch)?;
        let (id, _) = self.entry(no)?;
        // What the person is about to confirm, built from the choice the host was given: "from
        // label 1" would print everything again, and the window says so in its own words.
        let what = match choice {
            ResolveChoice::FirstUnconfirmed => {
                "continue from the first unconfirmed label".to_owned()
            }
            ResolveChoice::FromLabel(n) => {
                format!("continue from label {n} (it and later ones may print twice)")
            }
            ResolveChoice::Skip => "skip the doubtful labels and continue".to_owned(),
        };
        let title = self
            .title_of(batch)
            .map_or_else(String::new, |t| t.as_str().to_owned());
        let before = self.batch_facts(batch).await?;
        let labels = Some(before.1);
        // The window is about this batch and this choice: the digest holds the choice and the label
        // count it states.
        let operation = Operation::new(
            ConfirmKind::ResolveBatch,
            batch_target(batch),
            batch.number(),
            format!(
                "{choice:?}|{}",
                labels.map_or_else(|| "?".to_owned(), |n| n.to_string())
            ),
        );
        let mut summary = ConfirmSummary::new(operation.clone());
        summary.name = Some(display_text(&format!("{title}: {what}"), 200));
        summary.labels = labels;
        let port = self.port();
        let Some(answer) = port.ask(summary) else {
            if port.refused_by_gate() {
                return Err(ApiError::dialog_busy());
            }
            return Ok(None);
        };
        let Ok(proof) = origin::host_confirmation(answer, &operation) else {
            return Ok(None);
        };
        // The batch is read again: a batch that changed while the window was up is not resolved.
        if self.batch_facts(batch).await.ok() != Some(before) {
            return Err(ApiError::new(ApiErrorKind::Refused).with_code(CODE_CHANGED));
        }
        self.activate(no);
        self.do_resolve(proof, batch, id, choice).await.map(Some)
    }

    async fn do_resolve(
        &self,
        _proof: HostConfirmed,
        batch: BatchRef,
        id: BatchId,
        choice: ResolveChoice,
    ) -> Result<RunStatus, ApiError> {
        let from = match choice {
            ResolveChoice::FirstUnconfirmed => reyin::batch::ResumeFrom::FirstUnconfirmed,
            ResolveChoice::FromLabel(n) => reyin::batch::ResumeFrom::Label(n),
            ResolveChoice::Skip => reyin::batch::ResumeFrom::Skip,
        };
        self.on_service(move |s| s.resolve_interrupted(&id, from).map(|_| ()))
            .await?;
        self.status(batch).await
    }

    /// Start a batch that waits: asks the native window first.
    ///
    /// # Errors
    /// As [`RunHost::status`].
    pub async fn release(&self, batch: BatchRef) -> Result<Option<RunStatus>, ApiError> {
        // The count comes from the batch's own status, read here; a flow's batch has no title, so
        // its number tells two waiting batches apart.
        let title = self
            .title_of(batch)
            .map_or_else(String::new, |t| t.as_str().to_owned());
        let before = self.batch_facts(batch).await?;
        let labels = Some(before.1);
        let operation = Operation::new(
            ConfirmKind::ReleaseBatch,
            batch_target(batch),
            batch.number(),
            labels.map_or_else(|| "?".to_owned(), |n| n.to_string()),
        );
        let mut summary = ConfirmSummary::new(operation.clone());
        summary.name = Some(display_text(
            &format!("{title}, number {}", batch.number()),
            120,
        ));
        summary.labels = labels;
        let port = self.port();
        let Some(answer) = port.ask(summary) else {
            if port.refused_by_gate() {
                return Err(ApiError::dialog_busy());
            }
            return Ok(None);
        };
        let Ok(proof) = origin::host_confirmation(answer, &operation) else {
            return Ok(None);
        };
        // The batch is read again: a batch that changed while the window was up is not released.
        // (The daemon's own `release` stays the unknown for a second client: BA-25, a cloud case.)
        if self.batch_facts(batch).await.ok() != Some(before) {
            return Err(ApiError::new(ApiErrorKind::Refused).with_code(CODE_CHANGED));
        }
        self.do_release(proof, batch).await.map(Some)
    }

    async fn do_release(
        &self,
        proof: HostConfirmed,
        batch: BatchRef,
    ) -> Result<RunStatus, ApiError> {
        match batch {
            BatchRef::Daemon(n) => self.daemon().release(n, proof).await?,
            BatchRef::Local(no) => {
                let (id, _) = self.entry(no)?;
                self.activate(no);
                self.on_service(move |s| s.release(&id).map(|_| ())).await?;
            }
        }
        self.status(batch).await
    }

    /// What a window about a batch is built from: its phase and its label count. Read again after
    /// the window and compared: a batch that moved while the person read the window is
    /// not acted on.
    ///
    /// # Errors
    /// The status error: a batch that cannot be read is never asked about, and never acted on.
    async fn batch_facts(&self, batch: BatchRef) -> Result<(RunPhase, u64), ApiError> {
        self.status(batch).await.map(|s| (s.phase, s.labels))
    }

    /// The title the native window names the batch by: the journal's for a local one, none for a
    /// flow's batch (the service keeps no title).
    fn title_of(&self, batch: BatchRef) -> Option<DisplayText> {
        match batch {
            BatchRef::Local(no) => self
                .entries
                .borrow()
                .iter()
                .find(|e| e.no == no)
                .map(|e| e.title.clone()),
            BatchRef::Daemon(_) => Some(display_text(DAEMON_TITLE, 80)),
        }
    }

    /// The recent batches: this session's, the unfinished ones of the journal when the engine is up
    /// (or `look` may open it), and the background service's.
    ///
    /// # Errors
    /// `Busy` with `data_dir_locked` when `look` was asked and the service holds the data folder
    /// (the service's own batches are still listed by the caller).
    pub async fn recent(
        &self,
        look: bool,
        page: PageRequest,
    ) -> Result<Page<RecentBatch>, ApiError> {
        let mut list: Vec<RecentBatch> = Vec::new();
        let mut locked = None;
        let was_up = self.engine.is_running();
        if look || was_up {
            match self.on_service(|s| s.list()).await {
                Ok(records) => {
                    for record in &records {
                        let Ok(id) = record.id.parse::<BatchId>() else {
                            continue;
                        };
                        let title = display_text(&record.title, 80);
                        // Found in the journal, not started here: it pins the engine only if it is run.
                        let no = self.register(&id, &title, None, false);
                        list.push(RecentBatch {
                            batch: BatchRef::Local(no),
                            title,
                            phase: RunPhase::from_name(record.state.as_str()),
                            failed: u64::from(record.counts.failed + record.counts.interrupted),
                        });
                    }
                }
                Err(e)
                    if e.code
                        == Some(
                            reyin_editor_core::screens::batch::preview_step::CODE_DATA_DIR_LOCKED,
                        ) =>
                {
                    locked = Some(e);
                }
                Err(e) => return Err(e),
            }
            // The list opened the journal and nothing needs it: the engine goes again (an engine that
            // was up already, for a plan or a batch, is not touched).
            if !was_up {
                self.engine.release_if_idle();
            }
        }
        // This session's batches that are not in the journal's unfinished list: finished ones.
        let known: Vec<(u64, BatchId, DisplayText, (RunPhase, u64))> = self
            .entries
            .borrow()
            .iter()
            .map(|e| (e.no, e.id.clone(), e.title.clone(), e.last))
            .collect();
        for (no, id, title, last) in known {
            if list.iter().any(|r| r.batch == BatchRef::Local(no)) {
                continue;
            }
            if !self.engine.is_running() {
                // Not readable without the engine: where it stood at the last read.
                list.push(RecentBatch {
                    batch: BatchRef::Local(no),
                    title,
                    phase: last.0,
                    failed: last.1,
                });
                continue;
            }
            if let Ok(status) = self.on_service(move |s| s.status(&id)).await {
                let view = status_of(BatchRef::Local(no), None, &status);
                self.settle(no, &view);
                list.push(RecentBatch {
                    batch: BatchRef::Local(no),
                    title,
                    phase: view.phase,
                    failed: view.counts.failed + view.counts.interrupted,
                });
            }
        }
        let mut more = false;
        if let Ok((mut daemon, cut)) = self.daemon().list(page).await {
            list.append(&mut daemon);
            more = cut;
        }
        if list.is_empty()
            && let Some(error) = locked
        {
            return Err(error);
        }
        // Past what the screen holds: the page says there is more (the panel says so in words).
        let limit = MAX_RECENT.max(page.limit() as usize);
        more |= list.len() > limit;
        list.truncate(limit);
        let total = list.len() as u64;
        let next = more.then(|| Cursor::new("more".to_owned()));
        Ok(Page::new(list, page, next, Some(total)))
    }

    /// Save the failed rows: the rows are read from the journal a page at a time, the file text is
    /// built from fixed sentences, and the person chooses where it goes.
    ///
    /// # Errors
    /// As [`RunHost::status`], and the saver's.
    pub async fn save_failed(&self, batch: BatchRef) -> Result<FailedRowsOutcome, ApiError> {
        let mut rows: Vec<RunRow> = Vec::new();
        let mut from = 0u64;
        let mut cut = false;
        loop {
            let page = self
                .result_rows(batch, RunFilter::Failures, from, PageRequest::new(100, 100))
                .await?;
            let next = page
                .next
                .as_ref()
                .and_then(|c| c.as_str().parse::<u64>().ok());
            rows.extend(page.items().iter().cloned());
            match next {
                Some(n) if rows.len() < MAX_SAVED_ROWS => from = n,
                Some(_) => {
                    cut = true;
                    break;
                }
                None => break,
            }
        }
        if rows.is_empty() {
            return Ok(FailedRowsOutcome::NothingToSave);
        }
        rows.truncate(MAX_SAVED_ROWS);
        let count = rows.len() as u64;
        let text = failed_rows_file(&rows);
        let saver = Rc::clone(&self.saver.borrow());
        if saver.save("failed-rows.csv", text).await? {
            Ok(if cut {
                FailedRowsOutcome::SavedCut(count)
            } else {
                FailedRowsOutcome::Saved(count)
            })
        } else {
            Ok(FailedRowsOutcome::Cancelled)
        }
    }
}

/// [`map_run_error`] for the tests of other files.
#[cfg(test)]
pub(super) fn map_run_error_for_tests(error: &reyin::Error) -> ApiError {
    map_run_error(error)
}
