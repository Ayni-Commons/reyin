//! Step 4 of the batch job in the host: the printers, the plan, and the rows it holds.
//!
//! The plan is asynchronous: the data layer makes the records (the exposure gate), the engine plans
//! them on its worker, and the answer is a [`PlanSummary`]: counts, sentences and a handle. The rows
//! stay here behind the handle (`PlanRows`, in the gate), one plan at a time, and a page of them is
//! asked for with the handle; 100,000 rows are never copied into the view-model.
//!
//! **No authority is minted.** The plan is made under the unattended origin (by design):
//! it prints nothing, and a person's start belongs to the run step, which asks the person in a
//! native dialog and plans again under their origin. A printer that has not passed the hostile-value
//! test set therefore blocks this plan; the engine does no row work then, and the rows show what the
//! data layer found, marked not checked yet (the module notes of the view-model).
//!
//! **Memory.** The plan itself is dropped as soon as its counts and findings are read: what stays is
//! the table (held by the data store already) and the converted records, at most
//! `HELD_RECORDS_MAX_BYTES` (64 MiB, the engine's own cap); a plan above it is refused with the code
//! `plan_too_large` instead of being paged from a partial copy. While a plan is made there are two
//! copies at most (the engine's and the host's).

use super::drawing::DrawingHost;
use super::engine::{Engine, Running};
use super::exposure::{
    HELD_RECORDS_MAX_BYTES, PlanFault, PlanRows, SpecParts, map_for_plan, template_variables,
};
use reyin::batch::PlanOrigin;
use reyin::data::{Budget, CancelToken, DataError};
use reyin_editor_core::screens::batch::preview_step::{
    BlockingView, CODE_DEFAULT_UNFIT, CODE_PLAN_TOO_LARGE, CopiesSource, CounterView,
    DrawingAnswer, MAX_COUNTERS, MAX_PRINTERS, NoticeView, PlanRequest, PlanRow, PlanSummary,
    PrinterView, RowFilterView,
};
use reyin_editor_core::screens::{
    ApiError, ApiErrorKind, Cursor, Page, PageRequest, PlanHandle, PrinterChoice, display_text,
};
use reyin_model::ids::PrinterId;
use reyin_model::label::LabelDocument;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// How long one plan may take. Every row is rendered against the printer, so 100,000 rows take
/// minutes in a build without optimisation; the plan is asynchronous and cancellable meanwhile.
const PLAN_TIME: Duration = Duration::from_secs(900);
/// How long a look for printers listens.
const LOOK_FOR: Duration = Duration::from_secs(3);
/// The code of a plan that ended because the person cancelled it.
pub const CODE_CANCELLED: &str = "E-CANCELLED";
/// The code of a header decision the person has not confirmed.
pub const CODE_HEADER_UNCONFIRMED: &str = "header_unconfirmed";
/// The code of a range or copies value the engine refused.
pub const CODE_PLAN_REFUSED: &str = "plan_refused";
/// The code of a plan the engine could not make for a reason that is not about the rows.
pub const CODE_PLAN_FAILED: &str = "plan_failed";
/// The code of a printer choice that is not in the list.
pub const CODE_NO_PRINTER: &str = "no_printer";

/// Makes the snapshot of the committed mapping a plan is made from, for a range and a budget.
pub(super) type MakeInput<'a> =
    dyn Fn(Option<(u32, Option<u32>)>, Budget) -> Result<super::exposure::PlanInput, ApiError> + 'a;

/// The printers the session has seen. A printer gets a number the first time it is listed and keeps
/// it, whatever order a later list comes in and whether it is still there; a number is never
/// reused, so a [`PrinterChoice`] always names the printer it was made for.
#[derive(Default)]
pub(super) struct Printers {
    by_id: std::collections::BTreeMap<PrinterId, u32>,
    pub(super) by_number: std::collections::BTreeMap<u32, (PrinterId, String)>,
    /// The kind of link each printer was last listed with (from the engine's own table).
    links: std::collections::BTreeMap<PrinterId, reyin_model::transport::TransportKind>,
    next: u32,
}

impl Printers {
    /// The number of `id`, given now if it has none; the name is the latest one.
    pub(super) fn number_of(
        &mut self,
        id: PrinterId,
        name: String,
        transport: Option<reyin_model::transport::TransportKind>,
    ) -> u32 {
        if let Some(kind) = transport {
            self.links.insert(id.clone(), kind);
        }
        let number = match self.by_id.get(&id) {
            Some(n) => *n,
            None => {
                let n = self.next;
                self.next += 1;
                self.by_id.insert(id.clone(), n);
                n
            }
        };
        self.by_number.insert(number, (id, name));
        number
    }
}

impl Printers {
    /// The plain word for the link of `id`, from the host's own table (never from an engine
    /// message). A printer the table has not seen says "unknown link".
    pub(super) fn link_word(&self, id: &PrinterId) -> &'static str {
        use reyin_model::transport::TransportKind as K;
        match self.links.get(id) {
            Some(K::Usb) => "USB cable",
            Some(K::BtClassic) => "Bluetooth",
            Some(K::Ble) => "Bluetooth LE",
            Some(K::Tcp) => "network, not encrypted",
            Some(K::Sim) => "simulator",
            None => "unknown link",
        }
    }
}

/// The plan the host holds.
pub(super) struct Held {
    pub(super) id: u64,
    /// The mapping's epoch when the plan was made: its masks are those of that mapping, so a page
    /// asked for after the mapping changed is refused.
    pub(super) epoch: u64,
    pub(super) set: PlanRows,
    /// The template the plan was made from, with the variables the mapping gave it: the drawing of a
    /// row resolves this document against the row's record, never a newer one.
    pub(super) document: Arc<LabelDocument>,
    /// What step 4 asked for. Print starts what the host holds, never what the interface says now.
    pub(super) request: PlanRequest,
    /// The labels the preview counted (none while the printer checks had not run).
    pub(super) labels: Option<u64>,
    /// The printer's name, for the dialog and the batch's list entry.
    pub(super) printer_name: String,
    /// A digest of the template document the plan was made from (with the variables the mapping
    /// gave it): Print compares it with the library's now, so an edit of the same template between
    /// the preview and Print is "check again".
    pub(super) template_digest: String,
    /// The batch this plan started: a second press returns it and asks nothing.
    pub(super) started: Option<u64>,
}

/// The preview side of the host.
pub struct PreviewHost {
    pub(super) engine: std::rc::Rc<Engine>,
    pub(super) printers: RefCell<Printers>,
    pub(super) held: RefCell<Option<Held>>,
    /// The drawing of the selected row.
    pub(super) drawing: DrawingHost,
    /// The number of the newest plan asked for: only that plan may be stored (newest wins).
    latest: Cell<u64>,
    cancel: RefCell<Option<CancelToken>>,
    /// A start is in progress: a second press while it runs is refused.
    pub(super) starting: Cell<bool>,
    /// Where the saved printers (as Print screen choices) come from: the settings, unless a test
    /// names them, so no test of the batch depends on what another one stores.
    saved_source: RefCell<SavedSource>,
    /// Test seam: holds the blocking part of a start until the test lets it go.
    #[cfg(test)]
    pub(super) start_hold: RefCell<Option<std::sync::Arc<super::start::StartHold>>>,
    /// Test seam: told each time a plan hands its work to the engine's blocking task, so a test
    /// cancels while the engine is at work without waiting on the clock.
    #[cfg(test)]
    pub(super) plan_working: tokio::sync::Notify,
    /// Test seam: for each plan that reached the engine, its number and whether the engine itself
    /// ended it as cancelled (it stopped early, rather than running to the end and being dropped).
    #[cfg(test)]
    pub(super) engine_outcomes: RefCell<Vec<(u64, bool)>>,
    look_for: Cell<Duration>,
    /// The most bytes of records held for one plan.
    pub(super) cap: Cell<usize>,
    /// A number made when the host was built: part of every batch key, so a plan of another run of
    /// the editor never names an older batch.
    pub(super) session: u64,
}

/// What the blocking part of a plan gives back: plain data and the rows.
struct Planned {
    set: PlanRows,
    physical_labels: u64,
    blocking: Vec<(&'static str, bool)>,
    notices: Vec<&'static str>,
    counters: Vec<CounterView>,
    contains_secrets: bool,
    secret_names: Vec<String>,
    copies_name: Option<String>,
}

/// A digest of a template document, for "is it the same template now" (in this process only: not a
/// hash anyone stores or compares across runs).
pub(super) fn digest_of(doc: &LabelDocument) -> String {
    // A document that cannot be written down gets no digest that could match another one.
    match serde_json::to_vec(doc) {
        Ok(bytes) => sha256_hex(&[&bytes]),
        Err(error) => format!("unserializable:{error}"),
    }
}

/// SHA-256 as lowercase hex over the parts, each prefixed by its length (8 bytes, big endian).
pub(super) fn sha256_hex(parts: &[&[u8]]) -> String {
    use sha2::{Digest as _, Sha256};
    use std::fmt::Write as _;
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part);
    }
    hasher.finalize().iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn media_text(doc: &LabelDocument) -> Option<String> {
    // Micrometres to millimetres with one decimal at most: `100 x 60 mm`.
    let mm = |um: i32| {
        let tenths = (i64::from(um) + 50) / 100;
        if tenths % 10 == 0 {
            format!("{}", tenths / 10)
        } else {
            format!("{}.{}", tenths / 10, tenths % 10)
        }
    };
    let size = &doc.media.size;
    Some(match size.length {
        Some(length) => format!("{} x {} mm", mm(size.width.0), mm(length.0)),
        None => format!("{} mm wide", mm(size.width.0)),
    })
}

/// Gives the printer choices saved on the Print screen.
type SavedSource = Rc<dyn Fn() -> Vec<String>>;

/// The saved choices in the settings: the one list of printers the person has set up
/// (`print::prefs`, which owns it).
fn settings_saved_choices() -> Vec<String> {
    crate::print::prefs::known_printers()
        .printers
        .into_iter()
        .map(|p| p.choice)
        .collect()
}

/// The id the engine gives a printer registered by hand at an address (`kind:address`); a printer
/// a search found has an id made from its serial or vendor instead.
fn manual_id(address: &reyin::DeviceAddress) -> String {
    let kind = serde_json::to_string(&address.kind)
        .map(|s| s.trim_matches('"').to_string())
        .unwrap_or_else(|_| "unknown".into());
    format!("{kind}:{}", address.address)
}

/// The address and profile of each printer choice a batch can print to: the ones with an address
/// and a profile the catalog still has, and not Bluetooth (the batch engine registers no Bluetooth
/// provider, so it could never send to one).
fn targets_of<'a>(choices: impl Iterator<Item = &'a str>) -> Vec<(reyin::DeviceAddress, String)> {
    let catalog = reyin_profiles::Catalog::builtin();
    choices
        .filter(|c| !c.is_empty() && !super::queue::queue_refuses_bluetooth(c))
        .filter_map(super::queue::known_printer)
        .filter(|(_, profile)| catalog.device(profile).is_some())
        .take(MAX_PRINTERS)
        .collect()
}

fn map_fault(fault: PlanFault) -> ApiError {
    match fault {
        PlanFault::Data(DataError::Cancelled) => {
            ApiError::new(ApiErrorKind::Refused).with_code(CODE_CANCELLED)
        }
        PlanFault::Data(e) => super::data::map_data_error(&e),
        PlanFault::TooLarge => ApiError::new(ApiErrorKind::Limit).with_code(CODE_PLAN_TOO_LARGE),
        PlanFault::DefaultUnfit => {
            ApiError::new(ApiErrorKind::Refused).with_code(CODE_DEFAULT_UNFIT)
        }
        PlanFault::CopiesSecret => {
            ApiError::new(ApiErrorKind::Refused).with_code(super::mapping::CODE_COPIES_SECRET)
        }
    }
}

impl PreviewHost {
    /// A preview side on `engine`.
    #[must_use]
    pub fn new(engine: std::rc::Rc<Engine>) -> Self {
        Self {
            engine,
            printers: RefCell::new(Printers::default()),
            held: RefCell::new(None),
            drawing: DrawingHost::new(),
            latest: Cell::new(0),
            cancel: RefCell::new(None),
            starting: Cell::new(false),
            saved_source: RefCell::new(Rc::new(settings_saved_choices)),
            #[cfg(test)]
            start_hold: RefCell::new(None),
            #[cfg(test)]
            plan_working: tokio::sync::Notify::new(),
            #[cfg(test)]
            engine_outcomes: RefCell::new(Vec::new()),
            look_for: Cell::new(LOOK_FOR),
            cap: Cell::new(HELD_RECORDS_MAX_BYTES),
            session: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64),
        }
    }

    /// How long a look for printers listens (tests make it short).
    #[cfg(test)]
    pub(super) fn listen_for(&self, time: Duration) {
        self.look_for.set(time);
    }

    /// A smaller cap on the records held for a plan (tests of the refusal).
    #[cfg(test)]
    pub(super) fn set_cap(&self, bytes: usize) {
        self.cap.set(bytes);
    }

    /// The id of the printer a choice names (tests).
    #[cfg(test)]
    pub(super) fn id_of(&self, choice: PrinterChoice) -> Option<PrinterId> {
        self.printers
            .borrow()
            .by_number
            .get(&choice.index())
            .map(|(id, _)| id.clone())
    }

    /// The printers saved on the Print screen that a batch can print to.
    fn saved_targets(&self) -> Vec<(reyin::DeviceAddress, String)> {
        let source = Rc::clone(&self.saved_source.borrow());
        let choices = source();
        targets_of(choices.iter().map(String::as_str))
    }

    /// Name the saved printers instead of reading the settings (tests).
    #[cfg(test)]
    pub(super) fn use_saved_printers(&self, choices: Vec<String>) {
        *self.saved_source.borrow_mut() = Rc::new(move || choices.clone());
    }

    /// The printers Reyin knows; with `look` the host first looks for printers on the computer.
    ///
    /// # Errors
    /// `Busy` with the code `data_dir_locked` while the background service holds the data folder.
    pub async fn list_printers(
        &self,
        look: bool,
        page: PageRequest,
    ) -> Result<Page<PrinterView>, ApiError> {
        let running = self.engine.get().await?;
        let listen = self.look_for.get();
        // "Look for printers" is the engine's own search; the saved printers are added after it.
        // The printers the person saved on the Print screen are offered here too: the engine's
        // own list holds only what a search found, and a network printer is never found by one.
        let saved = self.saved_targets();
        let saved_addresses: Vec<reyin::DeviceAddress> =
            saved.iter().map(|(address, _)| address.clone()).collect();
        let found = tokio::task::spawn_blocking(move || {
            if look {
                // A look finds what is there now and adds it to what the journal knows.
                let _ = running.manager().discover(listen);
            }
            for (address, profile) in saved {
                // Naming the printer's address and profile again registers it once (the same id
                // every time); one that cannot be registered is left out, not an error.
                let _ = running.manager().add_manual(address, &profile);
            }
            running.manager().printers()
        })
        .await
        .map_err(|_| ApiError::new(ApiErrorKind::Unavailable))?
        .map_err(|_| ApiError::new(ApiErrorKind::Transport))?;
        // The engine's journal keeps every printer ever registered by hand, so it must not become a
        // second list of saved printers: one registered by hand that Settings no longer saves (it was
        // removed) is not offered. What a search found is not by-hand and stays.
        let found: Vec<_> = found
            .into_iter()
            .filter(|p| saved_addresses.contains(&p.address) || p.id.0 != manual_id(&p.address))
            .collect();
        let views: Vec<PrinterView> = {
            let mut known = self.printers.borrow_mut();
            found
                .into_iter()
                .take(MAX_PRINTERS)
                .map(|p| {
                    let number = known.number_of(p.id, p.name.clone(), Some(p.address.kind));
                    PrinterView::new(PrinterChoice::issue(number), &p.name)
                })
                .collect()
        };
        let total = views.len() as u64;
        Ok(Page::new(
            views,
            PageRequest::plan_rows(page.limit()),
            None,
            Some(total),
        ))
    }

    fn printer(&self, choice: PrinterChoice) -> Result<(PrinterId, String), ApiError> {
        self.printers
            .borrow()
            .by_number
            .get(&choice.index())
            .cloned()
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound).with_code(CODE_NO_PRINTER))
    }

    /// Stop the plan that is running.
    pub fn cancel_plan(&self) {
        if let Some(token) = self.cancel.borrow().as_ref() {
            token.cancel();
        }
    }

    /// Plan: see `BatchApi::plan`. `input` is the snapshot of the committed mapping, `doc` the
    /// template's document, `still_valid` says whether the table and the mapping it was made for are
    /// still the ones the job holds.
    ///
    /// # Errors
    /// See the trait.
    pub(super) async fn plan(
        &self,
        request: &PlanRequest,
        make_input: &MakeInput<'_>,
        document: &dyn Fn() -> Option<LabelDocument>,
        still_valid: &dyn Fn() -> bool,
        epoch: u64,
    ) -> Result<PlanSummary, ApiError> {
        let copies = request.copies.clamp(1, 1000);
        let range = match (request.first_row, request.last_row) {
            (None, None) => None,
            (first, last) => Some((first.unwrap_or(1).max(1), last)),
        };
        let (printer_id, printer_name) = self.printer(request.printer)?;
        let token = CancelToken::new();
        // Newest wins: a plan that is still running is stopped, and only the newest may be stored.
        let ticket = self.latest.get() + 1;
        self.latest.set(ticket);
        // From here Cancel stops this plan, also while the engine is still being built.
        if let Some(older) = self.cancel.borrow_mut().replace(token.clone()) {
            older.cancel();
        }
        let mut budget = Budget::default();
        budget.cancel = Some(token.clone());
        budget.wall_time = PLAN_TIME;
        let mut input = make_input(range, budget.clone())?;
        input.cap = self.cap.get();
        let mut doc = document().ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        doc.variables = template_variables(&input).map_err(map_fault)?;
        let running = self.engine.get().await?;
        let media = media_text(&doc);
        let title = request.title.as_str().to_owned();
        let header_confirmed = request.header_confirmed;
        let template_digest = digest_of(&doc);
        let held_doc = Arc::new(doc.clone());
        let task_doc = doc;
        let task = tokio::task::spawn_blocking(move || {
            plan_blocking(
                &running,
                &input,
                SpecParts {
                    template: task_doc,
                    printer: printer_id,
                    copies,
                    range,
                    title,
                    header_confirmed,
                },
                budget,
            )
        });
        #[cfg(test)]
        self.plan_working.notify_one();
        let planned = task
            .await
            .map_err(|_| ApiError::new(ApiErrorKind::Unavailable))?;
        #[cfg(test)]
        self.engine_outcomes.borrow_mut().push((
            ticket,
            matches!(&planned, Err(e) if e.code == Some(CODE_CANCELLED)),
        ));
        // The engine reports a cancelled plan as a data error; the host knows it asked (the person, or a
        // newer plan).
        if token.is_cancelled() || self.latest.get() != ticket {
            return Err(ApiError::new(ApiErrorKind::Refused).with_code(CODE_CANCELLED));
        }
        let planned = planned?;
        // The table or the mapping may have been released while this ran: the answer is stale.
        if !still_valid() {
            return Err(ApiError::new(ApiErrorKind::NotFound));
        }
        let summary = summarize(ticket, &planned, &printer_name, media, copies, range);
        *self.held.borrow_mut() = Some(Held {
            id: ticket,
            epoch,
            labels: summary.labels,
            printer_name: printer_name.clone(),
            request: request.clone(),
            set: planned.set,
            document: held_doc,
            template_digest,
            started: None,
        });
        Ok(summary)
    }

    /// The table of the held plan with this handle (Print re-plans from it).
    pub(super) fn table_of(&self, plan: PlanHandle) -> Option<u64> {
        self.held
            .borrow()
            .as_ref()
            .filter(|h| h.id == plan.id())
            .map(|h| h.request.table.id())
    }

    /// The application ends: the engine stops whatever is running.
    pub(super) fn shutdown(&self) {
        self.cancel_plan();
        *self.held.borrow_mut() = None;
        self.drawing.drop_all();
        self.engine.shutdown();
    }

    /// Whether the plan with this id is the one held (tests).
    #[cfg(test)]
    pub(super) fn holds(&self, id: u64) -> bool {
        self.held.borrow().as_ref().is_some_and(|h| h.id == id)
    }

    /// A page of the rows of a plan.
    ///
    /// # Errors
    /// `NotFound` when the handle is not the plan held, or the mapping changed after the plan was
    /// made (its masks are those of the older mapping).
    pub fn list(
        &self,
        plan: PlanHandle,
        filter: RowFilterView,
        from: u64,
        page: PageRequest,
        epoch: u64,
    ) -> Result<Page<PlanRow>, ApiError> {
        let held = self.held.borrow();
        let held = held
            .as_ref()
            .filter(|h| h.id == plan.id() && h.epoch == epoch)
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        let page = PageRequest::plan_rows(page.limit());
        let start = usize::try_from(from).unwrap_or(usize::MAX);
        let (items, total) = held.set.page(filter, start, page.limit() as usize);
        let end = start.saturating_add(items.len());
        let next = (u64::try_from(end).unwrap_or(u64::MAX) < total && !items.is_empty())
            .then(|| Cursor::new(end.to_string()));
        Ok(Page::new(items, page, next, Some(total)))
    }

    /// One row with the text of every variable.
    ///
    /// # Errors
    /// `NotFound` when the handle is not the plan held or the row is not in it.
    pub fn row_detail(
        &self,
        plan: PlanHandle,
        row_no: u64,
        epoch: u64,
    ) -> Result<PlanRow, ApiError> {
        let held = self.held.borrow();
        held.as_ref()
            .filter(|h| h.id == plan.id() && h.epoch == epoch)
            .and_then(|h| h.set.detail(row_no))
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))
    }

    /// The drawing of one row: see `BatchApi::row_drawing`. A masked value is never in the label that
    /// is drawn (the gate makes it), and nothing but PNG bytes and sizes leaves.
    ///
    /// # Errors
    /// `NotFound` when the handle is not the plan held, or the mapping changed after the plan was
    /// made (its masks are those of the older mapping).
    pub async fn row_drawing(
        &self,
        plan: PlanHandle,
        row_no: u64,
        draw_no: u64,
        epoch: u64,
    ) -> Result<DrawingAnswer, ApiError> {
        let current = || {
            self.held
                .borrow()
                .as_ref()
                .is_some_and(|h| h.id == plan.id() && h.epoch == epoch)
        };
        if !current() {
            self.drawing.drop_batch();
            return Err(ApiError::new(ApiErrorKind::NotFound));
        }
        self.drawing.note(plan.id(), draw_no);
        if let Some(kept) = self.drawing.kept_for(plan.id(), epoch, row_no) {
            return Ok(DrawingAnswer::Drawn(kept));
        }
        // One turn for a quick run of selections to settle on the newest.
        tokio::task::yield_now().await;
        if !self.drawing.is_newest(plan.id(), draw_no) {
            return Ok(DrawingAnswer::Stale);
        }
        let made = {
            let held = self.held.borrow();
            let held = held
                .as_ref()
                .filter(|h| h.id == plan.id() && h.epoch == epoch)
                .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
            held.set.drawing_of(row_no, &held.document)
        };
        let drawable = match made {
            Ok(drawable) => drawable,
            Err(reason) => return Ok(DrawingAnswer::Reason(reason)),
        };
        // Another may have been asked for while this waited for the one before it.
        let newest = || self.drawing.is_newest(plan.id(), draw_no);
        let Some(answer) = self.drawing.draw(drawable, &newest).await else {
            return Ok(DrawingAnswer::Stale);
        };
        if !current() {
            return Err(ApiError::new(ApiErrorKind::NotFound));
        }
        Ok(match answer {
            Ok(drawing) => {
                self.drawing.keep(plan.id(), epoch, row_no, &drawing);
                DrawingAnswer::Drawn(drawing)
            }
            Err(reason) => DrawingAnswer::Reason(reason),
        })
    }

    /// Let go of the plan (only the one held).
    pub fn release(&self, plan: PlanHandle) {
        let mut held = self.held.borrow_mut();
        if held.as_ref().is_some_and(|h| h.id == plan.id()) {
            *held = None;
            self.drawing.drop_batch();
        }
    }

    /// Let go of any plan and of the engine (the table it was made for was released or replaced):
    /// nothing is left to need the data folder.
    pub(super) fn clear(&self) {
        self.cancel_plan();
        *self.held.borrow_mut() = None;
        self.drawing.drop_batch();
        self.engine.release_if_idle();
    }

    /// Leave step 4: stop a plan that is running, let go of the plan and shut the engine down, so the
    /// data folder's lock is free for the background service. The recovery and the prune the batch
    /// service runs when it starts (BA-23) happen again the next time a plan builds it.
    pub fn leave(&self) {
        self.clear();
    }
}

/// The blocking part: make the records, plan them on the engine, read what the plan found, drop it.
fn plan_blocking(
    running: &Arc<Running>,
    input: &super::exposure::PlanInput,
    parts: SpecParts,
    budget: Budget,
) -> Result<Planned, ApiError> {
    let mapped = map_for_plan(input).map_err(map_fault)?;
    // The data layer's own header decision: the plan refuses it unconfirmed, and says so.
    if mapped.needs_header_confirmation() && !parts.header_confirmed {
        return Err(ApiError::new(ApiErrorKind::Refused).with_code(CODE_HEADER_UNCONFIRMED));
    }
    let (spec, mut set) = mapped.into_spec(parts);
    let plan = running
        .service()
        .plan_with_origin(spec, PlanOrigin::unattended(), budget)
        .map_err(|e| map_core_error(&e))?;
    let preview = plan.preview();
    let blocking = preview
        .blocking
        .iter()
        .map(|b| (b.slug, b.printer.is_some()))
        .collect();
    let notices = preview.notices.iter().map(|n| n.slug).collect();
    let counters = preview
        .counters
        .iter()
        .take(MAX_COUNTERS)
        .map(|c| CounterView {
            name: display_text(&c.name, 80),
            first: c.first,
            next_after: c.next_after,
        })
        .collect();
    let physical_labels = preview.physical_labels;
    let contains_secrets = preview.contains_secrets;
    set.absorb_plan(&plan);
    let secret_names = set.secret_labels(&input.decls);
    let copies_name = set.copies_column_name();
    drop(plan);
    Ok(Planned {
        set,
        physical_labels,
        blocking,
        notices,
        counters,
        contains_secrets,
        secret_names,
        copies_name,
    })
}

/// An error of the facade (the service's `BatchError` arrives inside it) as the screens get it.
pub(super) fn map_core_error(error: &reyin::Error) -> ApiError {
    match error.code {
        reyin::ErrorCode::EDocumentTooLarge => ApiError::new(ApiErrorKind::Limit),
        reyin::ErrorCode::EPrinterNotFound => {
            ApiError::new(ApiErrorKind::NotFound).with_code(CODE_NO_PRINTER)
        }
        reyin::ErrorCode::EInvalidDocument | reyin::ErrorCode::EUnsupportedOption => {
            ApiError::new(ApiErrorKind::Refused).with_code(CODE_PLAN_REFUSED)
        }
        // The engine runs in this process: a journal or state error is not "the background service".
        _ => ApiError::new(ApiErrorKind::Refused).with_code(CODE_PLAN_FAILED),
    }
}

fn summarize(
    id: u64,
    planned: &Planned,
    printer: &str,
    media: Option<String>,
    copies: u32,
    range: Option<(u32, Option<u32>)>,
) -> PlanSummary {
    let counts = planned.set.counts();
    let (first, last) = planned.set.row_bounds();
    let checked = planned.set.checked();
    let range_shown = range.map_or((first, last), |(a, b)| {
        (u64::from(a).max(first), b.map_or(last, u64::from).min(last))
    });
    PlanSummary {
        handle: PlanHandle::issue(id),
        rows_in_file: counts.in_file,
        selected: counts.selected,
        ready: counts.ready,
        attention: counts.attention,
        invalid: counts.invalid,
        skipped: counts.skipped,
        labels: checked.then_some(planned.physical_labels),
        printer: display_text(printer, 80),
        media: media.map(|m| display_text(&m, 40)),
        range: range_shown,
        range_chosen: counts.skipped > 0,
        copies: match &planned.copies_name {
            Some(name) => CopiesSource::Column(display_text(name, 80)),
            None => CopiesSource::Each(copies),
        },
        checked,
        blocking: planned
            .blocking
            .iter()
            .map(|(slug, _)| BlockingView::from_slug(slug, Some(printer)))
            .collect(),
        notices: planned
            .notices
            .iter()
            .map(|slug| NoticeView::from_slug(slug))
            .collect(),
        counters: planned.counters.clone(),
        secret_present: planned.contains_secrets,
        masked_names: planned
            .secret_names
            .iter()
            .map(|n| display_text(n, 80))
            .collect(),
        same_problem: planned.set.same_problem(),
    }
}
