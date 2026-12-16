//! The Batch workspace: the five-step stepper and the controller that drives steps 1 and 2.
//!
//! [`BatchWorkspace`] owns the job and the state of each step and talks to the host through the
//! [`BatchApi`](reyin_editor_core::screens::BatchApi) of the installed [`Host`](crate::host::Host);
//! the step components are pure and only report events. Steps 4 and 5 are the plain "comes later"
//! shell. Back is always safe: it changes the step and nothing else.
//!
//! **Step 3** asks the host for a proposal when it is entered (and not again when it is revisited
//! with the same template and file), applies each edit through the host one at a time (a second
//! edit while one runs is ignored), and keeps in the job only whether anything still stops Next.
//! The mapping itself, the samples and the saved mappings stay in the host. Every answer that
//! comes back is checked against the generation it was asked in.
//!
//! **Files.** A file is read only after the person answered the native open dialog. A dropped file
//! shows "Choose the file you dropped" and opens the dialog with the dropped folder and name as a
//! hint; the dropped path is never opened.

use super::FocusHeading;
use super::data_step::{DataEvent, DataStepView};
use super::map_step::{MapEvent, MapLoad, MapStepView, PickerState};
use super::preview_step::{PreviewEvent, PreviewScreen, PreviewStepView};
use super::recent::{RecentEvent, RecentPanel};
use super::run_step::{RunEvent, RunStepView};
use super::template_step::{TemplateEvent, TemplateLoad, TemplateStepView};
use crate::host;
use crate::screens::state::{self, DroppedFile};
use crate::ui::stepper::{Step as StepItem, Stepper};
use dioxus::prelude::*;
use reyin_editor_core::screens::batch::data_step::{
    DataState, DataSummary, Failure, FileHint, FormatChoice, MAX_ROWS_SHOWN, PickedFile,
    ReadChoices,
};
use reyin_editor_core::screens::batch::job::{BatchJob, Step};
use reyin_editor_core::screens::batch::map_step::{
    EditView, MapStep, MappingSummary, NameRefused, SaveNotice, SaveOutcome, validate_save_name,
};
use reyin_editor_core::screens::batch::preview_step::{
    CODE_DATA_DIR_LOCKED, DrawingAnswer, DrawingLoad, DrawingReason, PlanRequest, PreviewLoad,
    RowFilterView,
};
use reyin_editor_core::screens::batch::run_step::{
    BatchRef, FailedRowsOutcome, RunFilter, RunLoad, RunScreen, StartOutcome,
    action_failure_sentence, next_poll_delay, resolve_choice, run_state,
};
use reyin_editor_core::screens::batch::template_step::TemplateStep;
use reyin_editor_core::screens::{
    ApiError, BatchApi, DATA_PAGE_CAP, DisplayText, PageRequest, display_text,
};
use std::rc::Rc;

/// The five steps of the stepper, as stepper items: earlier steps are done, this one is current.
pub(crate) fn step_items(current: Step) -> Vec<StepItem> {
    Step::ALL
        .iter()
        .map(|step| match step.number().cmp(&current.number()) {
            std::cmp::Ordering::Less => StepItem::complete(step.title()),
            std::cmp::Ordering::Equal => StepItem::current(step.title()),
            std::cmp::Ordering::Greater => StepItem::upcoming(step.title()),
        })
        .collect()
}

/// The stepper of the batch job. A completed step can be revisited (Back is always safe).
#[component]
pub(crate) fn BatchStepper(current: Step, on_step: EventHandler<Step>) -> Element {
    rsx! {
        Stepper {
            id: "batch",
            label: "Batch steps",
            steps: step_items(current),
            on_step: move |index: usize| {
                if let Some(step) = Step::ALL.get(index) {
                    on_step.call(*step);
                }
            },
        }
    }
}

/// Steps 3 to 5: not built yet. A plainly marked container.
#[component]
pub(crate) fn LaterStep(step: Step, on_back: EventHandler<()>) -> Element {
    rsx! {
        section { class: "batch-step", "aria-label": "{step.title()}",
            div { class: "batch-heading",
                FocusHeading { title: step.title() }
                span { class: "batch-step-note", "Step {step.number()} of 5." }
            }
            p { class: "screen-placeholder",
                "Nothing here yet. This step comes in a later version of Reyin. Nothing has been printed."
            }
            div { class: "batch-foot",
                button { class: "btn", id: "later-back", r#type: "button", onclick: move |_| on_back.call(()), "Back" }
            }
        }
    }
}

/// The state of the workspace: signals, so the controller below is plain async code.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct Ctx {
    pub(crate) step: Signal<Step>,
    pub(crate) data: Signal<DataState>,
    pub(crate) job: Signal<BatchJob>,
    pub(crate) summary: Signal<Option<DataSummary>>,
    pub(crate) picked: Signal<Option<PickedFile>>,
    pub(crate) choices: Signal<ReadChoices>,
    pub(crate) template: Signal<TemplateLoad>,
    pub(crate) formats: Signal<Vec<FormatChoice>>,
    pub(crate) ignore_change: Signal<bool>,
    /// The open dialog is up: a second Choose is ignored until it is answered.
    pub(crate) picking: Signal<bool>,
    /// Counts the starts of a read, a ranking or a step back; an answer that comes back after a
    /// newer start is dropped, so a late ranking cannot write into a newer job.
    pub(crate) generation: Signal<u64>,
    /// Step 3: the mapping on screen.
    pub(crate) map: Signal<MapLoad>,
    /// Step 3: the open column picker, if one is.
    pub(crate) picker: Signal<Option<PickerState>>,
    /// Step 3: the saved mappings of the list.
    pub(crate) saved: Signal<Vec<MappingSummary>>,
    /// Step 3: a sentence about the last thing that did not work.
    pub(crate) map_notice: Signal<Option<&'static str>>,
    /// Step 3: an edit is running; a second one is ignored until it is answered.
    pub(crate) editing: Signal<bool>,
    /// Step 3: how many saved mappings there are in all, when the host said.
    pub(crate) saved_total: Signal<Option<u64>>,
    /// Step 3: the saved mappings could not be listed.
    pub(crate) saved_failed: Signal<bool>,
    /// Step 3: a page of saved mappings is being asked for; a second "Show more" is ignored.
    pub(crate) saved_loading: Signal<bool>,
    /// Counts the mappings made (a new proposal, a new table). An answer about a mapping (an edit,
    /// a saved mapping applied, a diff) is dropped only when a newer mapping exists; going Back does
    /// not make it stale, because the host has already applied it.
    pub(crate) map_epoch: Signal<u64>,
    /// Counts the mapping answers put on screen: the masks of the rows follow the mapping, so a
    /// page of rows that was asked for before one is not added to the rows after it.
    pub(crate) rows_epoch: Signal<u64>,
    /// Step 4: what is on screen.
    pub(crate) preview: Signal<PreviewScreen>,
    /// Step 4: counts the plans and the filter changes; a page of rows asked for before one is not
    /// added to the list after it.
    pub(crate) preview_epoch: Signal<u64>,
    /// Step 4: numbers the requests for the drawing of a row; the host draws the newest only and the
    /// screen ignores any answer that is not for the newest.
    pub(crate) draw_no: Signal<u64>,
    /// Step 5: what is on screen.
    pub(crate) run: Signal<RunScreen>,
    /// Step 5: counts the batches opened and the screens left; an answer that comes back after a
    /// newer one is dropped.
    pub(crate) run_epoch: Signal<u64>,
}

fn api() -> Option<Rc<dyn BatchApi>> {
    host::installed().map(|h| h.batch)
}

/// Milliseconds on a steady-enough clock for the speed of a run.
fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn named(text: &str) -> DisplayText {
    display_text(text, 80)
}

impl Ctx {
    /// A fresh workspace at step 1 with nothing chosen.
    pub(crate) fn new() -> Self {
        let formats = FormatChoice::ALL.to_vec();
        Self {
            step: Signal::new(Step::Data),
            data: Signal::new(DataState::Empty {
                formats: formats.clone(),
            }),
            job: Signal::new(BatchJob::default()),
            summary: Signal::new(None),
            picked: Signal::new(None),
            choices: Signal::new(ReadChoices::default()),
            template: Signal::new(TemplateLoad::Ranking),
            formats: Signal::new(formats),
            ignore_change: Signal::new(false),
            picking: Signal::new(false),
            generation: Signal::new(0),
            map: Signal::new(MapLoad::Loading),
            picker: Signal::new(None),
            saved: Signal::new(Vec::new()),
            map_notice: Signal::new(None),
            editing: Signal::new(false),
            saved_total: Signal::new(None),
            saved_failed: Signal::new(false),
            saved_loading: Signal::new(false),
            map_epoch: Signal::new(0),
            rows_epoch: Signal::new(0),
            preview: Signal::new(PreviewScreen::new()),
            preview_epoch: Signal::new(0),
            draw_no: Signal::new(0),
            run: Signal::new(RunScreen::opening()),
            run_epoch: Signal::new(0),
        }
    }

    /// Start a new generation: whatever is still running for an older one will be ignored.
    fn next_generation(mut self) -> u64 {
        let next = *self.generation.peek() + 1;
        self.generation.set(next);
        next
    }

    fn is_current(self, generation: u64) -> bool {
        *self.generation.peek() == generation
    }

    /// Start a new mapping: answers about an older one will be ignored.
    fn next_map_epoch(mut self) -> u64 {
        let next = *self.map_epoch.peek() + 1;
        self.map_epoch.set(next);
        next
    }

    /// The mapping on screen changed: a page of rows asked for before is stale.
    fn next_rows_epoch(mut self) {
        let next = *self.rows_epoch.peek() + 1;
        self.rows_epoch.set(next);
    }

    fn is_current_map(self, epoch: u64) -> bool {
        *self.map_epoch.peek() == epoch
    }

    fn empty_state(self) -> DataState {
        DataState::Empty {
            formats: self.formats.peek().clone(),
        }
    }

    /// Ask for the formats this build reads (the empty state lists them).
    pub(crate) async fn load_formats(mut self) {
        let Some(api) = api() else { return };
        if let Ok(caps) = api.capabilities().await {
            let found: Vec<FormatChoice> = caps
                .formats
                .iter()
                .filter_map(|e| FormatChoice::from_extension(e))
                .collect();
            if !found.is_empty() {
                self.formats.set(found.clone());
                if matches!(*self.data.peek(), DataState::Empty { .. }) {
                    self.data.set(DataState::Empty { formats: found });
                }
            }
        }
    }

    /// Open the native dialog (with a hint when a dropped file started this) and, if the person
    /// chose a file, read it. A cancelled dialog changes nothing.
    pub(crate) async fn pick(mut self, hint: Option<FileHint>) {
        let Some(api) = api() else { return };
        if *self.picking.peek() || matches!(*self.data.peek(), DataState::Reading { .. }) {
            return;
        }
        self.picking.set(true);
        let answer = api.pick_file(hint).await;
        self.picking.set(false);
        match answer {
            Ok(Some(file)) => self.start_file(file).await,
            Ok(None) => {}
            Err(error) => {
                self.data.set(DataState::Failed(Failure::from_error(
                    &named("the file"),
                    &error,
                )));
            }
        }
    }

    /// Read the sample data of the `n`-th template of the sample list, as if it were a picked file.
    /// The host resolves the index; one off the list is an error shown like any other.
    async fn sample(mut self, n: usize) {
        let Some(api) = api() else { return };
        if *self.picking.peek() || matches!(*self.data.peek(), DataState::Reading { .. }) {
            return;
        }
        match api.use_sample(n).await {
            Ok(file) => self.start_file(file).await,
            Err(error) => {
                self.data.set(DataState::Failed(Failure::from_error(
                    &named("the sample data"),
                    &error,
                )));
            }
        }
    }

    /// A new file starts at step 1, whatever step the drop or the click came from.
    async fn start_file(mut self, file: PickedFile) {
        self.step.set(Step::Data);
        self.template.set(TemplateLoad::Ranking);
        // Whatever was dropped has been dealt with: the person chose the file.
        *state::DROPPED.write() = None;
        self.choices.set(ReadChoices::default());
        self.picked.set(Some(file.clone()));
        self.read(file).await;
    }

    /// Read `file` with the current choices.
    async fn read(mut self, file: PickedFile) {
        let Some(api) = api() else { return };
        self.data.set(DataState::Reading {
            name: file.name.clone(),
            size_bytes: file.size_bytes,
        });
        let choices = *self.choices.peek();
        let generation = self.next_generation();
        // A new read makes a new table: the mapping made for the old one is gone.
        self.next_map_epoch();
        self.map.set(MapLoad::Loading);
        self.picker.set(None);
        self.map_notice.set(None);
        let answer = api.read_data(file.handle, choices).await;
        if !self.is_current(generation) {
            // A newer read or step has taken over; this answer is stale.
            return;
        }
        match answer {
            Ok(summary) => {
                let mut job = self.job.peek().clone();
                job.set_loaded(file.handle, &summary);
                if summary.rows == 0 {
                    // Nothing to keep: the empty file is an error state.
                    api.release_data(summary.table);
                }
                self.job.set(job);
                let state = DataState::loaded(summary.clone(), &self.job.peek(), false);
                self.summary.set(Some(summary));
                self.ignore_change.set(false);
                self.data.set(state);
            }
            Err(error) => {
                self.job.write().clear();
                self.summary.set(None);
                let failure = Failure::from_error(&file.name, &error);
                if failure.is_cancel() {
                    self.data.set(self.empty_state());
                } else {
                    self.data.set(DataState::Failed(failure));
                }
            }
        }
    }

    /// Rebuild the state of a loaded file from the job (a confirmation was given, or the file
    /// changed), keeping the rows already shown.
    fn refresh_state(mut self, changed: bool) {
        let Some(summary) = self.summary.peek().clone() else {
            return;
        };
        let shown = match &*self.data.peek() {
            DataState::Loaded(view) => Some(view.rows.clone()),
            _ => None,
        };
        let mut state = DataState::loaded(summary, &self.job.peek(), changed);
        if let (DataState::Loaded(view), Some(rows)) = (&mut state, shown) {
            view.rows = rows;
            view.refresh_more_rows();
        }
        self.data.set(state);
    }

    async fn more_rows(mut self) {
        let Some(api) = api() else { return };
        let Some(table) = self.job.peek().table() else {
            return;
        };
        // Rows kept and drawn are capped: ask for a page, but never past the cap.
        let (from, limit) = match &*self.data.peek() {
            DataState::Loaded(view) if view.more_rows => (
                view.rows.len() as u64,
                view.next_page_limit().min(DATA_PAGE_CAP),
            ),
            _ => return,
        };
        let generation = *self.generation.peek();
        let rows_epoch = *self.rows_epoch.peek();
        if let Ok(page) = api.data_rows(table, from, PageRequest::data(limit)).await {
            // The host masks a column while a secret variable reads it: a page asked for before the
            // mapping changed may have been made with other masks, and is not added to the rows.
            if !self.is_current(generation) || *self.rows_epoch.peek() != rows_epoch {
                return;
            }
            self.data.with_mut(|state| {
                if let DataState::Loaded(view) = state {
                    let room = MAX_ROWS_SHOWN.saturating_sub(view.rows.len());
                    view.rows.extend(page.items().iter().take(room).cloned());
                    view.refresh_more_rows();
                }
            });
        }
    }

    /// Step 1's Next: make sure the file is still the one that was read, then rank the templates.
    async fn next_from_data(mut self) {
        let Some(api) = api() else { return };
        if !self.job.peek().can_enter(Step::Template) {
            return;
        }
        let (file, table) = {
            let job = self.job.peek();
            (job.file(), job.table())
        };
        let (Some(file), Some(table)) = (file, table) else {
            return;
        };
        let generation = self.next_generation();
        if !*self.ignore_change.peek() {
            let checked = api.check_unchanged(file).await;
            if !self.is_current(generation) {
                return;
            }
            match checked {
                Ok(()) => {}
                Err(ApiError {
                    code: Some(ApiError::CODE_FILE_CHANGED),
                    ..
                }) => {
                    self.refresh_state(true);
                    return;
                }
                Err(error) => {
                    let name = self.job.peek().file_name().cloned().unwrap_or_default();
                    self.data
                        .set(DataState::Failed(Failure::from_error(&name, &error)));
                    return;
                }
            }
        }
        self.template.set(TemplateLoad::Ranking);
        self.step.set(Step::Template);
        let ranked = api.rank_templates(table).await;
        if !self.is_current(generation) {
            // Back, or another file, came first: this ranking is for a job that is gone.
            return;
        }
        match ranked {
            Ok(ranking) => {
                let step = TemplateStep::new(ranking);
                self.job.write().choose_template(step.choice());
                self.template.set(TemplateLoad::Ready(step));
            }
            Err(error) => self.template.set(TemplateLoad::Failed(error)),
        }
    }

    /// What the person did on step 1.
    pub(crate) async fn data_event(mut self, event: DataEvent, dropped: Option<DroppedFile>) {
        match event {
            DataEvent::Choose => self.pick(None).await,
            DataEvent::ChooseDropped => {
                // The dropped path comes from the page: it is a hint for the dialog, no more.
                let hint = dropped.as_ref().map(|d| FileHint::from_dropped(&d.path));
                self.pick(hint).await;
            }
            DataEvent::Sample(n) => self.sample(n).await,
            DataEvent::Cancel => {
                if let Some(api) = api() {
                    api.cancel_read();
                }
            }
            DataEvent::Choices(choices) => {
                let Some(file) = self.picked.peek().clone() else {
                    return;
                };
                self.choices.set(choices);
                self.read(file).await;
            }
            DataEvent::ConfirmHeader => {
                self.job.write().confirm_header();
                self.refresh_state(false);
            }
            DataEvent::ConfirmReading => {
                self.job.write().confirm_reading();
                self.refresh_state(false);
            }
            DataEvent::MoreRows => self.more_rows().await,
            DataEvent::Reload => {
                let Some(file) = self.picked.peek().clone() else {
                    return;
                };
                self.read(file).await;
            }
            DataEvent::Keep => {
                self.ignore_change.set(true);
                self.refresh_state(false);
            }
            DataEvent::Next => self.next_from_data().await,
        }
    }

    /// What the person did on step 2.
    pub(crate) fn template_event(mut self, event: TemplateEvent) {
        match event {
            TemplateEvent::Back => {
                // A ranking still running belongs to the step we are leaving.
                self.next_generation();
                self.step.set(Step::Data);
            }
            // The workspace turns this into a pick (it needs the dropped file); nothing here.
            TemplateEvent::ChooseDropped => {}
            TemplateEvent::Next => {
                if self.job.peek().can_enter(Step::Map) {
                    spawn(self.enter_map());
                }
            }
            TemplateEvent::Select(index) => self.change_template(|step| {
                step.select(index);
            }),
            TemplateEvent::Clear => self.change_template(TemplateStep::clear),
            TemplateEvent::UseSaved(yes) => {
                self.change_template(|step| step.use_saved_mapping(yes))
            }
        }
    }

    fn change_template(mut self, change: impl FnOnce(&mut TemplateStep)) {
        let mut choice = None;
        self.template.with_mut(|load| {
            if let TemplateLoad::Ready(step) = load {
                change(step);
                choice = Some(step.choice());
            }
        });
        if let Some(choice) = choice {
            self.job.write().choose_template(choice);
            // Another template invalidates the mapping made for the first.
            if self.job.peek().mapping().is_none() {
                self.map.set(MapLoad::Loading);
                self.picker.set(None);
            }
        }
    }

    // ---- step 3 -----------------------------------------------------------------------------

    /// The title of the template chosen in step 2.
    fn template_title(self) -> DisplayText {
        let key = self.job.peek().template().map(|t| t.key.index());
        match (&*self.template.peek(), key) {
            (TemplateLoad::Ready(step), Some(i)) => step
                .ranking()
                .matches
                .get(i)
                .map(|m| m.title.clone())
                .unwrap_or_default(),
            _ => DisplayText::default(),
        }
    }

    /// Enter step 3: ask the host for a proposal, unless this template and file already have one.
    pub(crate) async fn enter_map(mut self) {
        let Some(api) = api() else { return };
        if !self.job.peek().can_enter(Step::Map) {
            return;
        }
        let (table, choice) = {
            let job = self.job.peek();
            (job.table(), job.template())
        };
        let (Some(table), Some(choice)) = (table, choice) else {
            return;
        };
        // Back and forward again with the same template and file keeps the mapping.
        if self.job.peek().mapping().is_some() && matches!(*self.map.peek(), MapLoad::Ready(_)) {
            self.step.set(Step::Map);
            return;
        }
        let generation = self.next_generation();
        let epoch = self.next_map_epoch();
        self.map.set(MapLoad::Loading);
        self.picker.set(None);
        self.map_notice.set(None);
        self.step.set(Step::Map);
        let answer = api.propose_mapping(table, choice, None).await;
        if !self.is_current(generation) {
            // Back, another file or another template came first: this proposal is not for them.
            return;
        }
        match answer {
            Ok(view) => {
                let recognised = view.recognised.filter(|_| choice.use_saved_mapping);
                let secret = view.has_secret();
                self.show_view(view);
                if secret {
                    self.remask_rows(table).await;
                }
                self.load_saved(0).await;
                if !self.is_current_map(epoch) {
                    return;
                }
                // A saved mapping the person asked for in step 2 is shown with its differences
                // first; nothing is applied until they say so.
                if let Some(id) = recognised {
                    self.choose_saved(id, epoch).await;
                }
            }
            Err(error) => self.map.set(MapLoad::Failed(error)),
        }
    }

    /// Put a mapping view on screen (keeping what is open over it) and tell the job where it stands.
    fn show_view(mut self, view: reyin_editor_core::screens::batch::map_step::MappingView) {
        self.next_rows_epoch();
        self.hide_column_names(&view.hidden_columns());
        let mut step = match &*self.map.peek() {
            MapLoad::Ready(old) => {
                let mut kept = old.clone();
                kept.set_view(view);
                kept
            }
            _ => MapStep::new(view),
        };
        // A step that was not Ready before starts with nothing open.
        if !matches!(*self.map.peek(), MapLoad::Ready(_)) {
            step.close_panel();
        }
        self.job.write().set_mapping(Some(step.progress()));
        self.map.set(MapLoad::Ready(step));
    }

    /// Load a page of the saved mappings (the first, or the next one with `from`). A list that
    /// cannot be read says so; it is not left stale.
    async fn load_saved(mut self, from: u64) {
        let Some(api) = api() else { return };
        match api
            .list_mappings(from, PageRequest::data(DATA_PAGE_CAP))
            .await
        {
            Ok(page) => {
                if from == 0 {
                    self.saved.set(page.items().to_vec());
                } else {
                    self.saved
                        .with_mut(|saved| saved.extend(page.items().iter().cloned()));
                }
                self.saved_total.set(page.total);
                self.saved_failed.set(false);
            }
            Err(_) => self.saved_failed.set(true),
        }
    }

    /// The columns a secret variable reads are named by position on every screen that prints the
    /// names of the file's columns (steps 1 to 3 keep their own copy of the read summary). The
    /// names are not given back when the secret is unbound: they stay positional until a new file.
    fn hide_column_names(mut self, hidden: &std::collections::BTreeSet<usize>) {
        if hidden.is_empty() {
            return;
        }
        self.summary.with_mut(|summary| {
            if let Some(summary) = summary {
                summary.name_by_position(hidden);
            }
        });
        self.data.with_mut(|state| {
            if let DataState::Loaded(view) = state {
                view.summary.name_by_position(hidden);
            }
        });
    }

    /// The host masks a secret column in every row page from now on: show the rows again from it,
    /// so the first rows of step 1 do not keep the values they were read with.
    async fn remask_rows(mut self, table: reyin_editor_core::screens::TableHandle) {
        let Some(api) = api() else { return };
        let Ok(page) = api
            .data_rows(table, 0, PageRequest::data(DATA_PAGE_CAP))
            .await
        else {
            return;
        };
        // Whatever step is on screen, the rows are replaced: unmasked rows must not stay behind. Only
        // a different table (another file was read meanwhile) makes the answer not ours.
        if self.job.peek().table() != Some(table) {
            return;
        }
        let first: Vec<_> = page
            .items()
            .iter()
            .take(reyin_editor_core::screens::batch::data_step::FIRST_ROWS)
            .cloned()
            .collect();
        self.summary.with_mut(|summary| {
            if let Some(summary) = summary {
                summary.first_rows = first.clone();
            }
        });
        self.data.with_mut(|state| {
            if let DataState::Loaded(view) = state {
                view.rows = page.items().to_vec();
                view.refresh_more_rows();
            }
        });
    }

    /// Show the differences of a saved mapping before it is applied.
    async fn choose_saved(
        mut self,
        id: reyin_editor_core::screens::batch::map_step::MappingId,
        epoch: u64,
    ) {
        let Some(api) = api() else { return };
        let answer = api.mapping_diff(id).await;
        if !self.is_current_map(epoch) {
            return;
        }
        match answer {
            Ok(diff) => {
                self.map.with_mut(|load| {
                    if let MapLoad::Ready(step) = load {
                        step.show_diff(id, diff);
                    }
                });
                self.sync_progress();
            }
            Err(error) => self.map_notice.set(Some(error.kind.sentence())),
        }
    }

    /// Tell the job what step 3 left (after the panel or the view changed).
    fn sync_progress(mut self) {
        let progress = match &*self.map.peek() {
            MapLoad::Ready(step) => Some(step.progress()),
            _ => None,
        };
        self.job.write().set_mapping(progress);
    }

    /// Load a page of columns for the open picker.
    async fn fill_picker(mut self, from: u64) {
        let Some(api) = api() else { return };
        let Some(state) = self.picker.peek().clone() else {
            return;
        };
        let generation = *self.generation.peek();
        let query = (!state.query.is_empty()).then(|| state.query.clone());
        let asked = state.query.clone();
        let answer = api
            .mapping_columns(
                state.variable,
                query,
                from,
                PageRequest::data(DATA_PAGE_CAP),
            )
            .await;
        // A newer step, or another variable or filter, came first: this page is not for it.
        if !self.is_current(generation) {
            return;
        }
        let Ok(page) = answer else {
            self.picker.set(None);
            return;
        };
        self.picker.with_mut(|current| {
            if let Some(p) = current
                && p.variable == state.variable
                && p.query == asked
            {
                if from == 0 {
                    p.items.clear();
                }
                p.items.extend(page.items().iter().cloned());
                p.total = page.total;
                p.more = page.next.is_some();
                p.loading = false;
            }
        });
    }

    /// Apply edits through the host, one batch at a time.
    async fn edit(mut self, edits: Vec<EditView>) {
        let Some(api) = api() else { return };
        if *self.editing.peek() || !matches!(*self.map.peek(), MapLoad::Ready(_)) {
            return;
        }
        self.editing.set(true);
        self.map_notice.set(None);
        let epoch = *self.map_epoch.peek();
        let table = self.job.peek().table();
        let answer = api.edit_mapping(&edits).await;
        self.editing.set(false);
        // The host applied the edit even if the person went Back meanwhile: show it, unless a
        // newer mapping (another proposal or file) has taken over.
        if !self.is_current_map(epoch) {
            return;
        }
        match answer {
            Ok(view) => {
                let secret = view.has_secret();
                self.show_view(view);
                if secret && let Some(table) = table {
                    self.remask_rows(table).await;
                }
            }
            Err(error) => {
                self.map_notice.set(Some(error.kind.sentence()));
                // A batch can fail after some of its edits were applied: show what the host holds.
                if let Ok(view) = api.edit_mapping(&[]).await
                    && self.is_current_map(epoch)
                {
                    self.show_view(view);
                }
            }
        }
    }

    /// What the person did on step 3.
    pub(crate) async fn map_event(mut self, event: MapEvent) {
        match event {
            MapEvent::Back => {
                // An answer still on its way belongs to the step we are leaving.
                self.next_generation();
                self.picker.set(None);
                self.step.set(Step::Template);
            }
            MapEvent::Next => {
                if self.job.peek().can_enter(Step::Preview) {
                    self.enter_preview().await;
                }
            }
            MapEvent::Retry => self.enter_map().await,
            MapEvent::OpenPicker(variable) => {
                self.picker.set(Some(PickerState {
                    variable,
                    query: String::new(),
                    items: Vec::new(),
                    total: None,
                    more: false,
                    loading: true,
                }));
                self.fill_picker(0).await;
            }
            MapEvent::ClosePicker => self.picker.set(None),
            MapEvent::PickerQuery(query) => {
                self.picker.with_mut(|p| {
                    if let Some(p) = p {
                        p.query = query;
                        p.loading = true;
                    }
                });
                self.fill_picker(0).await;
            }
            MapEvent::PickerMore => {
                let from = self
                    .picker
                    .peek()
                    .as_ref()
                    .map_or(0, |p| p.items.len() as u64);
                self.picker.with_mut(|p| {
                    if let Some(p) = p {
                        p.loading = true;
                    }
                });
                self.fill_picker(from).await;
            }
            MapEvent::Pick { variable, column } => {
                self.picker.set(None);
                self.edit(vec![EditView::Bind { variable, column }]).await;
            }
            MapEvent::Edit(edit) => self.edit(vec![edit]).await,
            MapEvent::SubmitDefault { variable, text } => {
                let row = match &*self.map.peek() {
                    MapLoad::Ready(step) => step
                        .view()
                        .variables
                        .iter()
                        .find(|r| r.index == variable)
                        .cloned(),
                    _ => None,
                };
                let Some(row) = row else { return };
                match EditView::set_default(&row, &text) {
                    Ok(edit) => self.edit(vec![edit]).await,
                    Err(refused) => self.map_notice.set(Some(refused.sentence())),
                }
            }
            MapEvent::OpenSave => {
                let suggested = format!("{} mapping", self.template_title());
                self.map.with_mut(|load| {
                    if let MapLoad::Ready(step) = load {
                        step.open_save(&suggested);
                    }
                });
                self.sync_progress();
            }
            MapEvent::SaveName(name) => self.map.with_mut(|load| {
                if let MapLoad::Ready(step) = load {
                    step.set_save_name(&name);
                }
            }),
            MapEvent::SaveCancel | MapEvent::KeepMine => {
                self.map.with_mut(|load| {
                    if let MapLoad::Ready(step) = load {
                        step.close_panel();
                    }
                });
                self.sync_progress();
            }
            MapEvent::SaveSubmit { replace } => self.save(replace).await,
            MapEvent::ChooseSaved(id) => {
                let epoch = *self.map_epoch.peek();
                self.choose_saved(id, epoch).await;
            }
            MapEvent::SavedMore => {
                if *self.saved_loading.peek() {
                    return;
                }
                self.saved_loading.set(true);
                let from = self.saved.peek().len() as u64;
                self.load_saved(from).await;
                self.saved_loading.set(false);
            }
            MapEvent::ApplySaved(id) => {
                let Some(api) = api() else { return };
                // One change to the mapping at a time: an edit is still running.
                if *self.editing.peek() {
                    return;
                }
                self.editing.set(true);
                let epoch = *self.map_epoch.peek();
                let table = self.job.peek().table();
                let answer = api.apply_mapping(id).await;
                self.editing.set(false);
                if !self.is_current_map(epoch) {
                    return;
                }
                match answer {
                    Ok(view) => {
                        let secret = view.has_secret();
                        self.map.with_mut(|load| {
                            if let MapLoad::Ready(step) = load {
                                step.close_panel();
                            }
                        });
                        self.show_view(view);
                        if secret && let Some(table) = table {
                            self.remask_rows(table).await;
                        }
                    }
                    Err(error) => self.map_notice.set(Some(error.kind.sentence())),
                }
            }
        }
    }

    /// Save the mapping under the name in the dialog.
    async fn save(mut self, replace: bool) {
        let Some(api) = api() else { return };
        let name = match &*self.map.peek() {
            MapLoad::Ready(step) => match step.panel() {
                reyin_editor_core::screens::batch::map_step::Panel::Save(form) => form.name.clone(),
                _ => return,
            },
            _ => return,
        };
        let notice = |this: Self, notice: Option<SaveNotice>| {
            let mut map = this.map;
            map.with_mut(|load| {
                if let MapLoad::Ready(step) = load {
                    step.set_save_notice(notice);
                }
            });
        };
        if let Err(refused) = validate_save_name(&name) {
            notice(self, Some(SaveNotice::Name(refused)));
            return;
        }
        let epoch = *self.map_epoch.peek();
        let answer = api.save_mapping(name, replace).await;
        if !self.is_current_map(epoch) {
            return;
        }
        match answer {
            Ok(SaveOutcome::Saved) => {
                self.map.with_mut(|load| {
                    if let MapLoad::Ready(step) = load {
                        step.close_panel();
                    }
                });
                self.sync_progress();
                self.load_saved(0).await;
            }
            Ok(SaveOutcome::WouldReplace(existing)) => {
                notice(self, Some(SaveNotice::Exists(existing)));
            }
            Err(error) if error.code == Some("name_refused") => {
                notice(self, Some(SaveNotice::Name(NameRefused::Reserved)));
            }
            Err(_) => notice(self, Some(SaveNotice::Failed)),
        }
    }

    // ---- step 4: check the labels ----------------------------------------------------------------

    /// The handle of the plan on screen, if there is one.
    fn plan_handle(self) -> Option<reyin_editor_core::screens::PlanHandle> {
        match &self.preview.peek().load {
            PreviewLoad::Ready(summary) => Some(summary.handle),
            _ => None,
        }
    }

    /// Let the host go of the plan on screen.
    fn release_plan(self, api: &dyn BatchApi) {
        if let Some(handle) = self.plan_handle() {
            api.release_plan(handle);
        }
    }

    fn next_preview_epoch(mut self) -> u64 {
        let next = *self.preview_epoch.peek() + 1;
        self.preview_epoch.set(next);
        next
    }

    /// Enter step 4: look for the printers the engine knows, then plan with the first one.
    pub(crate) async fn enter_preview(mut self) {
        let Some(api) = api() else { return };
        if !self.job.peek().can_enter(Step::Preview) {
            return;
        }
        // Whatever the mapping was when an earlier plan was made, it may have changed: plan again.
        self.release_plan(api.as_ref());
        self.job.with_mut(|j| j.set_plan_ready(false));
        let generation = self.next_generation();
        self.next_preview_epoch();
        self.preview.with_mut(|p| {
            p.load = PreviewLoad::Printers;
            p.rows.clear();
            p.detail = None;
            p.drawing = DrawingLoad::None;
            p.selected = None;
            p.total = None;
            p.more = false;
            p.filter = RowFilterView::All;
            p.notice = None;
        });
        self.step.set(Step::Preview);
        self.load_printers(false, generation).await;
    }

    /// Ask for the printers (looking for new ones when `look`), then plan.
    async fn load_printers(mut self, look: bool, generation: u64) {
        let Some(api) = api() else { return };
        let answer = api
            .list_printers(
                look,
                PageRequest::plan_rows(reyin_editor_core::screens::PLAN_ROW_PAGE_CAP),
            )
            .await;
        if !self.is_current(generation) {
            return;
        }
        match answer {
            Err(error) => self.preview_failed(error),
            Ok(page) => {
                let printers = page.items().to_vec();
                let keep = self.preview.peek().printer;
                let choice = keep
                    .filter(|c| printers.iter().any(|p| p.choice == *c))
                    .or_else(|| printers.first().map(|p| p.choice));
                self.preview.with_mut(|p| {
                    p.printers = printers.clone();
                    p.printer = choice;
                });
                if choice.is_none() {
                    self.preview.with_mut(|p| p.load = PreviewLoad::NoPrinters);
                } else {
                    self.plan_now(generation).await;
                }
            }
        }
    }

    fn preview_failed(mut self, error: ApiError) {
        let locked = error.code == Some(CODE_DATA_DIR_LOCKED);
        self.preview.with_mut(|p| {
            p.load = if locked {
                PreviewLoad::Locked
            } else {
                PreviewLoad::Failed(error)
            };
        });
    }

    /// The header's boxes as a request, or the sentence that says what is wrong with them.
    fn plan_request(self) -> Result<PlanRequest, &'static str> {
        let screen = self.preview.peek().clone();
        let job = self.job.peek().clone();
        let number = |text: &str| -> Result<Option<u32>, ()> {
            let text = text.trim();
            if text.is_empty() {
                return Ok(None);
            }
            match text.parse::<u32>() {
                Ok(n) if n >= 1 => Ok(Some(n)),
                _ => Err(()),
            }
        };
        let copies = match number(&screen.copies) {
            Ok(Some(n)) if n <= 1000 => n,
            Ok(None) => 1,
            _ => return Err("Copies must be a whole number from 1 to 1,000."),
        };
        let (Ok(first), Ok(last)) = (number(&screen.first), number(&screen.last)) else {
            return Err("The first and the last row must be whole numbers from 1.");
        };
        if let (Some(a), Some(b)) = (first, last)
            && a > b
        {
            return Err("The first row must not come after the last row.");
        }
        let (Some(table), Some(printer)) = (job.table(), screen.printer) else {
            return Err("Choose a printer first.");
        };
        Ok(PlanRequest {
            table,
            printer,
            copies,
            first_row: first,
            last_row: last,
            title: job
                .file_name()
                .cloned()
                .unwrap_or_else(|| display_text("batch", 80)),
            header_confirmed: job.header_confirmed(),
        })
    }

    /// Plan with the header's choices: asynchronous, with Cancel.
    async fn plan_now(mut self, generation: u64) {
        let Some(api) = api() else { return };
        let request = match self.plan_request() {
            Ok(request) => request,
            Err(sentence) => {
                self.preview.with_mut(|p| p.notice = Some(sentence));
                return;
            }
        };
        self.release_plan(api.as_ref());
        self.job.with_mut(|j| j.set_plan_ready(false));
        let epoch = self.next_preview_epoch();
        self.preview.with_mut(|p| {
            p.load = PreviewLoad::Running;
            p.rows.clear();
            p.detail = None;
            p.drawing = DrawingLoad::None;
            p.selected = None;
            p.total = None;
            p.more = false;
            p.notice = None;
        });
        let answer = api.plan(request).await;
        if !self.is_current(generation) || *self.preview_epoch.peek() != epoch {
            // Back, another file or a newer plan came first: this answer is not for them. The host
            // holds only the newest plan, so nothing is left to release here.
            return;
        }
        match answer {
            Ok(summary) => {
                let printable = summary.ready > 0;
                self.preview
                    .with_mut(|p| p.load = PreviewLoad::Ready(Box::new(summary)));
                self.job.with_mut(|j| j.set_plan_ready(printable));
                self.load_rows(true).await;
            }
            Err(error) if error.code == Some("E-CANCELLED") => {
                self.preview.with_mut(|p| {
                    p.load = PreviewLoad::Choose;
                    p.notice = Some("The check was stopped. Nothing was changed.");
                });
            }
            Err(error) => self.preview_failed(error),
        }
    }

    /// Load a page of the list under the filter: the first (`reset`) or the next.
    async fn load_rows(mut self, reset: bool) {
        let Some(api) = api() else { return };
        let (Some(handle), filter, from) = ({
            let p = self.preview.peek();
            (
                match &p.load {
                    PreviewLoad::Ready(s) => Some(s.handle),
                    _ => None,
                },
                p.filter,
                if reset { 0 } else { p.rows.len() as u64 },
            )
        }) else {
            return;
        };
        let epoch = if reset {
            self.next_preview_epoch()
        } else {
            *self.preview_epoch.peek()
        };
        self.preview.with_mut(|p| {
            p.loading_rows = true;
            if reset {
                p.rows.clear();
                p.total = None;
                p.more = false;
            }
        });
        let answer = api
            .plan_rows(
                handle,
                filter,
                from,
                PageRequest::plan_rows(reyin_editor_core::screens::PLAN_ROW_PAGE_CAP),
            )
            .await;
        if *self.preview_epoch.peek() != epoch {
            return;
        }
        match answer {
            Ok(page) => {
                let first = page.items().first().map(|r| r.row_no);
                self.preview.with_mut(|p| {
                    p.rows.extend(page.items().iter().cloned());
                    p.total = page.total;
                    p.more = page.next.is_some();
                    p.loading_rows = false;
                });
                if reset
                    && self
                        .preview
                        .peek()
                        .selected
                        .is_none_or(|n| !self.preview.peek().rows.iter().any(|r| r.row_no == n))
                    && let Some(first) = first
                {
                    self.select_row(first).await;
                }
            }
            Err(_) => self.preview.with_mut(|p| {
                p.loading_rows = false;
                p.notice = Some("The rows could not be listed. Check again.");
            }),
        }
    }

    /// Show the text of every variable of one row, and its drawing.
    async fn select_row(mut self, row_no: u64) {
        let Some(api) = api() else { return };
        let Some(handle) = self.plan_handle() else {
            return;
        };
        let epoch = *self.preview_epoch.peek();
        self.preview.with_mut(|p| p.selected = Some(row_no));
        let answer = api.row_detail(handle, row_no).await;
        if *self.preview_epoch.peek() != epoch || self.preview.peek().selected != Some(row_no) {
            return;
        }
        match answer {
            Ok(row) => {
                let prints = row.state.prints();
                self.preview.with_mut(|p| {
                    p.detail = Some(row);
                    p.drawing = if prints {
                        DrawingLoad::Asking
                    } else {
                        DrawingLoad::Reason(DrawingReason::NotPrinted)
                    };
                });
                if prints {
                    self.draw_row(api.as_ref(), handle, row_no, epoch).await;
                }
            }
            Err(_) => self.preview.with_mut(|p| {
                p.detail = None;
                p.drawing = DrawingLoad::None;
                p.notice = Some("That row could not be shown. Check again.");
            }),
        }
    }

    /// Ask for the drawing of the selected row. Only the newest request counts: an answer for an
    /// older one, for another row or for an older plan is dropped.
    async fn draw_row(
        mut self,
        api: &dyn BatchApi,
        handle: reyin_editor_core::screens::PlanHandle,
        row_no: u64,
        epoch: u64,
    ) {
        let draw_no = *self.draw_no.peek() + 1;
        self.draw_no.set(draw_no);
        let answer = api.row_drawing(handle, row_no, draw_no).await;
        if *self.preview_epoch.peek() != epoch
            || *self.draw_no.peek() != draw_no
            || self.preview.peek().selected != Some(row_no)
        {
            return;
        }
        let shown = match answer {
            Ok(DrawingAnswer::Drawn(drawing)) => DrawingLoad::Drawn(drawing),
            Ok(DrawingAnswer::Reason(reason)) => DrawingLoad::Reason(reason),
            // A newer request is on its way: this answer is not for the screen.
            Ok(DrawingAnswer::Stale) => return,
            Err(_) => DrawingLoad::Reason(DrawingReason::CouldNotDraw),
        };
        self.preview.with_mut(|p| p.drawing = shown);
    }

    /// Leave step 4: an answer still on its way is dropped, the plan is stopped and released, and the
    /// engine is let go of so the data folder is free for the background service.
    pub(crate) fn leave_preview(mut self) {
        self.job.with_mut(|j| j.set_plan_ready(false));
        if let Some(api) = api() {
            api.cancel_plan();
            self.release_plan(api.as_ref());
            api.release_engine();
        }
        self.next_generation();
        self.next_preview_epoch();
        self.preview.with_mut(|p| p.load = PreviewLoad::Choose);
    }

    /// A click on a step of the stepper: only a completed step can be revisited (Back is always
    /// safe), and leaving step 4 lets go of its plan and the engine.
    pub(crate) fn go_back_to(mut self, to: Step) {
        let from = *self.step.peek();
        if to.number() < from.number() {
            if from == Step::Run {
                // A running batch is not stopped by leaving: the screen only goes back when nothing
                // was started (a start is not running either).
                // Not while a start is running (the person confirmed in the window, the host is
                // planning again and will start): leaving would hide a batch that is printing.
                let starting = matches!(self.run.peek().load, RunLoad::Starting | RunLoad::Opening);
                if self.run.peek().status().is_some() || self.run.peek().busy || starting {
                    return;
                }
                self.next_run_epoch();
                if to != Step::Preview {
                    self.leave_preview();
                }
            } else if from == Step::Preview {
                self.leave_preview();
            }
            self.step.set(to);
        }
    }

    /// What the person did on step 4.
    pub(crate) async fn preview_event(mut self, event: PreviewEvent) {
        match event {
            PreviewEvent::Back | PreviewEvent::BackToColumns => {
                self.leave_preview();
                self.step.set(Step::Map);
            }
            PreviewEvent::Next => self.enter_run(),
            PreviewEvent::Copies(text) => self.preview.with_mut(|p| p.copies = text),
            PreviewEvent::First(text) => self.preview.with_mut(|p| p.first = text),
            PreviewEvent::Last(text) => self.preview.with_mut(|p| p.last = text),
            PreviewEvent::ChoosePrinter(choice) => {
                self.preview.with_mut(|p| p.printer = Some(choice));
                let generation = self.next_generation();
                self.plan_now(generation).await;
            }
            PreviewEvent::Apply | PreviewEvent::Retry => {
                let generation = self.next_generation();
                if self.preview.peek().printer.is_some() {
                    self.plan_now(generation).await;
                } else {
                    self.load_printers(false, generation).await;
                }
            }
            PreviewEvent::LookForPrinters => {
                let generation = self.next_generation();
                self.preview.with_mut(|p| p.load = PreviewLoad::Printers);
                self.load_printers(true, generation).await;
            }
            PreviewEvent::CheckAgain => {
                let generation = self.next_generation();
                self.preview.with_mut(|p| p.load = PreviewLoad::Printers);
                self.load_printers(false, generation).await;
            }
            PreviewEvent::Filter(filter) => {
                if self.preview.peek().filter != filter {
                    self.preview.with_mut(|p| p.filter = filter);
                    self.load_rows(true).await;
                }
            }
            PreviewEvent::More => {
                if !self.preview.peek().loading_rows {
                    self.load_rows(false).await;
                }
            }
            PreviewEvent::Select(row_no) => self.select_row(row_no).await,
            PreviewEvent::StepRow(delta) => {
                let target = {
                    let p = self.preview.peek();
                    let at = p
                        .selected
                        .and_then(|n| p.rows.iter().position(|r| r.row_no == n));
                    at.and_then(|at| {
                        let to = if delta < 0 {
                            at.checked_sub(1)
                        } else {
                            Some(at + 1)
                        };
                        to.and_then(|to| p.rows.get(to)).map(|r| r.row_no)
                    })
                };
                if let Some(n) = target {
                    self.select_row(n).await;
                }
            }
            PreviewEvent::Cancel => {
                if matches!(self.preview.peek().load, PreviewLoad::Running)
                    && let Some(api) = api()
                {
                    api.cancel_plan();
                }
            }
        }
    }

    // ---- step 5: print, watch, pause and recover ---------------------------------------------------

    fn next_run_epoch(mut self) -> u64 {
        let next = *self.run_epoch.peek() + 1;
        self.run_epoch.set(next);
        next
    }

    /// On to step 5 from a plan that can print: the plan and the engine stay (Print starts exactly the
    /// plan the host holds).
    pub(crate) fn enter_run(mut self) {
        let summary = match &self.preview.peek().load {
            PreviewLoad::Ready(summary) => (**summary).clone(),
            _ => return,
        };
        if !self.job.peek().can_enter(Step::Run) {
            return;
        }
        self.next_run_epoch();
        self.run.set(RunScreen::ready(summary));
        self.step.set(Step::Run);
    }

    /// Show a batch: its status, then its rows.
    pub(crate) async fn open_batch(mut self, batch: BatchRef) {
        let epoch = self.next_run_epoch();
        self.run.set(RunScreen::opening());
        self.step.set(Step::Run);
        self.refresh_status(batch, epoch, true).await;
    }

    /// Read the status of the batch on screen; the rows are read again when the change counter moved.
    async fn refresh_status(mut self, batch: BatchRef, epoch: u64, force_rows: bool) {
        let Some(api) = api() else { return };
        let answer = api.batch_status(batch).await;
        if *self.run_epoch.peek() != epoch {
            return;
        }
        match answer {
            Ok(status) => {
                let reload = force_rows || self.run.peek().rows_seq != Some(status.seq);
                self.run.with_mut(|r| {
                    r.rate.record(now_millis(), status.counts.printed);
                    r.load = RunLoad::Status(Box::new(status.clone()));
                });
                if reload {
                    self.load_rows_at(None, epoch).await;
                }
            }
            Err(error) if error.code == Some(CODE_DATA_DIR_LOCKED) => {
                self.run.with_mut(|r| r.load = RunLoad::Locked);
            }
            Err(error) => {
                if self.run.peek().status().is_some() {
                    self.run
                        .with_mut(|r| r.notice = Some(action_failure_sentence(&error)));
                } else {
                    self.run.with_mut(|r| r.load = RunLoad::Failed(error));
                }
            }
        }
    }

    /// A page of results. `from` is the row number to start at; `None` reads the page that is on
    /// screen again.
    async fn load_rows_at(mut self, from: Option<u64>, epoch: u64) {
        let Some(api) = api() else { return };
        let (Some(status), filter, at) = ({
            let r = self.run.peek();
            (
                r.status().cloned(),
                r.filter,
                from.unwrap_or_else(|| r.page_starts.last().copied().unwrap_or(0)),
            )
        }) else {
            return;
        };
        self.run.with_mut(|r| r.loading_rows = true);
        let answer = api
            .batch_rows(status.batch, filter, at, RunScreen::page())
            .await;
        if *self.run_epoch.peek() != epoch {
            return;
        }
        match answer {
            Ok(page) => {
                let next = page
                    .next
                    .as_ref()
                    .and_then(|c| c.as_str().parse::<u64>().ok());
                let total = match filter {
                    RunFilter::All => status.counts.total(),
                    RunFilter::Failures => status.counts.failed + status.counts.interrupted,
                };
                self.run.with_mut(|r| {
                    r.rows = page.items().to_vec();
                    r.more = next.is_some();
                    r.next_from = next;
                    r.total = Some(total);
                    r.loading_rows = false;
                    r.rows_seq = Some(status.seq);
                });
            }
            Err(error) => self.run.with_mut(|r| {
                r.loading_rows = false;
                r.notice = Some(action_failure_sentence(&error));
            }),
        }
    }

    /// Print: the host asks the person in the operating system's window and does the rest.
    async fn print(mut self) {
        let Some(api) = api() else { return };
        let Some(handle) = self.plan_handle() else {
            return;
        };
        if !self.run.peek().can_print() {
            return;
        }
        let prior = self.run.peek().load.clone();
        let epoch = self.next_run_epoch();
        self.run.with_mut(|r| {
            r.load = RunLoad::Starting;
            r.notice = None;
        });
        let answer = api.start_batch(handle).await;
        // A batch that started is listed whatever the screen did meanwhile (it can be opened from
        // the recent batches).
        if matches!(answer, Ok(StartOutcome::Started { .. })) {
            state::refresh_recent(false);
        }
        if *self.run_epoch.peek() != epoch {
            return;
        }
        match answer {
            Ok(StartOutcome::Declined) => self.run.with_mut(|r| {
                r.load = prior;
                r.notice = Some("Nothing was started. Press Print when you are ready.");
            }),
            Ok(StartOutcome::Started { batch, created }) => {
                if created {
                    self.refresh_new_batch(batch, epoch).await;
                } else {
                    // A second press: the batch exists already, and nothing prints twice.
                    self.run
                        .with_mut(|r| r.load = RunLoad::AlreadyStarted(batch));
                }
            }
            Ok(StartOutcome::Changed) => self.run.with_mut(|r| r.load = RunLoad::Changed),
            Ok(StartOutcome::Checked(view)) => self.run.with_mut(|r| {
                r.load = RunLoad::Checked(view);
                r.large_ack = false;
            }),
            Err(error) if error.code == Some(CODE_DATA_DIR_LOCKED) => {
                self.run.with_mut(|r| r.load = RunLoad::Locked);
            }
            Err(error) => self
                .run
                .with_mut(|r| r.load = RunLoad::CouldNotStart(error)),
        }
    }

    /// The batch that was just started, read for the first time (same epoch as the start).
    async fn refresh_new_batch(mut self, batch: BatchRef, epoch: u64) {
        self.run.with_mut(|r| {
            r.clear_rows();
            r.load = RunLoad::Opening;
        });
        self.refresh_status(batch, epoch, true).await;
    }

    /// A control (pause, continue, stop, retry, start, the choice, save) on the batch on screen.
    async fn act(mut self, event: RunEvent) {
        let Some(api) = api() else { return };
        let Some(status) = self.run.peek().status().cloned() else {
            return;
        };
        if self.run.peek().busy {
            return;
        }
        let batch = status.batch;
        // The choice after an interrupted run is checked before anything is asked.
        let choice = if event == RunEvent::Resolve {
            let r = self.run.peek();
            match resolve_choice(r.pick, &r.from_label, status.doubtful) {
                Ok(choice) => Some(choice),
                Err(sentence) => {
                    drop(r);
                    self.run.with_mut(|r| r.notice = Some(sentence));
                    return;
                }
            }
        } else {
            None
        };
        let epoch = *self.run_epoch.peek();
        self.run.with_mut(|r| {
            r.busy = true;
            r.notice = None;
        });
        let result = match (&event, choice) {
            (RunEvent::Pause, _) => api.pause_batch(batch).await.map(Some),
            (RunEvent::Resume, _) => api.resume_batch(batch).await.map(Some),
            (RunEvent::Stop, _) => api.cancel_batch(batch).await.map(Some),
            (RunEvent::Retry, _) => api.retry_batch(batch).await.map(Some),
            (RunEvent::Start, _) => api.release_batch(batch).await,
            (RunEvent::Resolve, Some(choice)) => api.resolve_batch(batch, choice).await,
            (RunEvent::SaveFailed, _) => {
                let outcome = api.save_failed_rows(batch).await;
                if *self.run_epoch.peek() == epoch {
                    self.run.with_mut(|r| {
                        r.busy = false;
                        r.notice = Some(match outcome {
                            Ok(FailedRowsOutcome::Saved(_)) => "The failed rows were saved.",
                            Ok(FailedRowsOutcome::SavedCut(_)) => {
                                "The first 100,000 failed rows were saved. The rest are not in the file."
                            }
                            Ok(FailedRowsOutcome::Cancelled) => "Nothing was saved.",
                            Ok(FailedRowsOutcome::NothingToSave) => "No row failed.",
                            Err(ref e) => action_failure_sentence(e),
                        });
                    });
                }
                return;
            }
            _ => return,
        };
        if *self.run_epoch.peek() != epoch {
            return;
        }
        self.run.with_mut(|r| r.busy = false);
        match result {
            Ok(Some(status)) => {
                self.run.with_mut(|r| {
                    r.rate.record(now_millis(), status.counts.printed);
                    r.load = RunLoad::Status(Box::new(status));
                    r.pick = reyin_editor_core::screens::batch::run_step::ResolvePick::Nothing;
                });
                self.load_rows_at(None, epoch).await;
            }
            Ok(None) => self.run.with_mut(|r| {
                r.notice = Some("Nothing was changed.");
            }),
            Err(error) => self.run.with_mut(|r| {
                r.notice = Some(action_failure_sentence(&error));
            }),
        }
    }

    /// A batch chosen in the list of recent batches (Resume, Retry failed rows, Open).
    pub(crate) async fn recent_event(self, event: RecentEvent) {
        match event {
            RecentEvent::Close => *state::RECENT_OPEN.write() = false,
            RecentEvent::Open(batch, retry) => {
                *state::RECENT_OPEN.write() = false;
                self.open_batch(batch).await;
                if retry {
                    self.run_event(RunEvent::Retry).await;
                }
            }
        }
    }

    /// What the person did on step 5.
    pub(crate) async fn run_event(mut self, event: RunEvent) {
        match event {
            RunEvent::Back => {
                if !self.run.peek().busy && !matches!(self.run.peek().load, RunLoad::Starting) {
                    self.go_back_to(Step::Preview);
                }
            }
            RunEvent::Close => self.finish(),
            RunEvent::LargeAck(on) => self.run.with_mut(|r| r.large_ack = on),
            RunEvent::Print => self.print().await,
            RunEvent::Pause
            | RunEvent::Resume
            | RunEvent::Stop
            | RunEvent::Retry
            | RunEvent::SaveFailed
            | RunEvent::Start
            | RunEvent::Resolve => self.act(event).await,
            RunEvent::Pick(pick) => self.run.with_mut(|r| r.pick = pick),
            RunEvent::FromLabel(text) => self.run.with_mut(|r| {
                r.from_label = text;
                r.pick = reyin_editor_core::screens::batch::run_step::ResolvePick::FromLabel;
            }),
            RunEvent::Jump(text) => self.run.with_mut(|r| r.jump = text),
            RunEvent::Filter(filter) => {
                if self.run.peek().filter != filter {
                    let epoch = *self.run_epoch.peek();
                    self.run.with_mut(|r| {
                        r.filter = filter;
                        r.clear_rows();
                    });
                    self.load_rows_at(Some(0), epoch).await;
                }
            }
            RunEvent::NextPage => {
                let epoch = *self.run_epoch.peek();
                let next = self.run.peek().next_from;
                if let Some(next) = next
                    && !self.run.peek().loading_rows
                {
                    self.run.with_mut(|r| r.page_starts.push(next));
                    self.load_rows_at(Some(next), epoch).await;
                }
            }
            RunEvent::PrevPage => {
                let epoch = *self.run_epoch.peek();
                if self.run.peek().page_starts.len() > 1 && !self.run.peek().loading_rows {
                    self.run.with_mut(|r| {
                        r.page_starts.pop();
                    });
                    self.load_rows_at(None, epoch).await;
                }
            }
            RunEvent::JumpGo => {
                let epoch = *self.run_epoch.peek();
                let typed = self.run.peek().jump.trim().to_owned();
                match typed.parse::<u64>() {
                    Ok(n) if n >= 1 => {
                        self.run.with_mut(|r| {
                            r.page_starts = if n > 1 { vec![0, n] } else { vec![0] };
                        });
                        self.load_rows_at(Some(n), epoch).await;
                    }
                    _ => self.run.with_mut(|r| {
                        r.notice = Some("The row must be a whole number from 1.");
                    }),
                }
            }
            RunEvent::Refresh | RunEvent::CheckAgain => {
                if let Some(status) = self.run.peek().status().cloned() {
                    let epoch = *self.run_epoch.peek();
                    self.refresh_status(status.batch, epoch, true).await;
                } else if let RunLoad::Locked | RunLoad::Failed(_) = self.run.peek().load {
                    // Nothing opened yet: ask for the recent batches again from the workspace.
                }
            }
            RunEvent::OpenStarted(batch) => self.open_batch(batch).await,
        }
    }

    /// The timer of step 5: read the status again after the delay the state asks for. A state with no
    /// delay is looked at again later (a Retry can make a finished batch run again).
    pub(crate) async fn poll(self) {
        loop {
            let (state, batch, busy) = {
                let r = self.run.peek();
                (run_state(&r), r.status().map(|s| s.batch), r.busy)
            };
            match (next_poll_delay(state), batch) {
                (Some(delay), Some(batch)) => {
                    tokio::time::sleep(delay).await;
                    if !busy && *self.step.peek() == Step::Run {
                        let epoch = *self.run_epoch.peek();
                        self.refresh_status(batch, epoch, false).await;
                    }
                }
                _ => tokio::time::sleep(std::time::Duration::from_millis(500)).await,
            }
        }
    }

    /// The batch is over for this window: the job is cleared and step 1 shows. A batch that is still
    /// printing keeps printing (the host keeps its engine).
    pub(crate) fn finish(mut self) {
        self.next_run_epoch();
        if let Some(api) = api() {
            api.cancel_plan();
            self.release_plan(api.as_ref());
            if let Some(table) = self.job.peek().table() {
                api.release_data(table);
            }
            api.release_engine();
        }
        let formats = self.formats.peek().clone();
        self.next_generation();
        self.next_preview_epoch();
        self.job.set(BatchJob::default());
        self.summary.set(None);
        self.picked.set(None);
        self.choices.set(ReadChoices::default());
        self.data.set(DataState::Empty { formats });
        self.template.set(TemplateLoad::Ranking);
        self.map.set(MapLoad::Loading);
        self.picker.set(None);
        self.preview.set(PreviewScreen::new());
        self.run.set(RunScreen::opening());
        self.step.set(Step::Data);
        state::refresh_recent(false);
    }

    /// Let go of the held table (the workspace was left).
    pub(crate) fn release(self) {
        let table = self.job.peek().table();
        if let Some(api) = api() {
            api.cancel_plan();
            self.release_plan(api.as_ref());
            if let Some(table) = table {
                api.release_data(table);
            }
            // The engine and its lock go with the workspace.
            api.release_engine();
        }
    }
}

/// The Batch workspace: stepper, then the screen of the current step.
#[component]
pub(crate) fn BatchWorkspace(dropped: Option<DroppedFile>) -> Element {
    let ctx = use_hook(Ctx::new);
    use_hook(|| {
        spawn(ctx.load_formats());
    });
    use_drop(move || ctx.release());
    // The timer of step 5.
    use_future(move || ctx.poll());
    rsx! { WorkspaceBody { ctx, dropped } }
}

/// The body of the workspace over a given state (the tests drive the state by hand).
#[component]
pub(crate) fn WorkspaceBody(ctx: Ctx, dropped: Option<DroppedFile>) -> Element {
    let step = (ctx.step)();
    let dragging = state::DRAGGING();
    let shown = match ((ctx.data)(), &dropped) {
        // A drag over the window comes first; the name of the file is not known before the drop.
        (DataState::Empty { .. }, _) if dragging => DataState::Dragging,
        (DataState::Empty { .. }, Some(file)) => DataState::Dropped {
            name: file.name.clone(),
        },
        (state, _) => state,
    };
    let dropped_for_events = dropped.clone();
    let dropped_for_template = dropped.clone();
    let dropped_name = dropped.as_ref().map(|d| d.name.clone());
    rsx! {
        div { class: "batch-workspace",
            if state::RECENT_OPEN() {
                RecentPanel {
                    items: state::RECENT(),
                    more: state::RECENT_MORE(),
                    on_event: move |event: RecentEvent| {
                        spawn(ctx.recent_event(event));
                    },
                }
            }
            BatchStepper {
                current: step,
                on_step: move |to: Step| ctx.go_back_to(to),
            }
            match step {
                Step::Data => rsx! {
                    DataStepView {
                        state: shown,
                        choices: (ctx.choices)(),
                        dropped: dropped_name.clone(),
                        on_event: move |event: DataEvent| {
                            let dropped = dropped_for_events.clone();
                            spawn(ctx.data_event(event, dropped));
                        },
                    }
                },
                Step::Template => match (ctx.summary)() {
                    Some(file) => rsx! {
                        TemplateStepView {
                            file,
                            load: (ctx.template)(),
                            dropped: dropped_name.clone(),
                            on_event: move |event: TemplateEvent| {
                                if event == TemplateEvent::ChooseDropped {
                                    let dropped = dropped_for_template.clone();
                                    spawn(ctx.data_event(DataEvent::ChooseDropped, dropped));
                                } else {
                                    ctx.template_event(event);
                                }
                            },
                        }
                    },
                    None => rsx! {
                        LaterStep {
                            step,
                            on_back: move |()| {
                                let mut step = ctx.step;
                                step.set(Step::Data);
                            },
                        }
                    },
                },
                Step::Map => match (ctx.summary)() {
                    Some(file) => rsx! {
                        MapStepView {
                            file,
                            template: ctx.template_title(),
                            load: (ctx.map)(),
                            picker: (ctx.picker)(),
                            saved: (ctx.saved)(),
                            saved_total: (ctx.saved_total)(),
                            saved_failed: (ctx.saved_failed)(),
                            notice: (ctx.map_notice)(),
                            on_event: move |event: MapEvent| {
                                spawn(ctx.map_event(event));
                            },
                        }
                    },
                    None => rsx! {
                        LaterStep {
                            step,
                            on_back: move |()| {
                                let mut step = ctx.step;
                                step.set(Step::Data);
                            },
                        }
                    },
                },
                Step::Preview => match (ctx.summary)() {
                    Some(file) => rsx! {
                        PreviewStepView {
                            file_name: file.file_name.clone(),
                            screen: (ctx.preview)(),
                            on_event: move |event: PreviewEvent| {
                                spawn(ctx.preview_event(event));
                            },
                        }
                    },
                    None => rsx! {
                        LaterStep {
                            step,
                            on_back: move |()| {
                                let mut step = ctx.step;
                                step.set(Step::Data);
                            },
                        }
                    },
                },
                Step::Run => rsx! {
                    RunStepView {
                        file_name: (ctx.job)().file_name().cloned(),
                        screen: (ctx.run)(),
                        on_event: move |event: RunEvent| {
                            spawn(ctx.run_event(event));
                        },
                    }
                },
            }
        }
    }
}
