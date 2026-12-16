//! The in-process batch engine, as [`BatchApi`]: what this build can read, the data file steps
//! (pick, read, page, check, release) and the template ranking. It calls no batch service yet;
//! The preview and run steps use the facade's service handle here.
//!
//! The adapter holds one picked-files table, one data store, one template host and one mapping
//! host (step 3), and opens a
//! file only through a handle the picker made (see [`super::pick`]).

use super::confirm::ConfirmPort;
use super::data::{self, DataHost};
use super::engine::Engine;
use super::mapping::{Job, MappingHost};
use super::pick::{FilePicker, PickedFiles, default_picker};
use super::preview::PreviewHost;
use super::run::{DaemonBatches, FailedRowsSaver, NoDaemon, RunHost, default_saver};
use super::templates::TemplateHost;
use async_trait::async_trait;
use reyin::data::Format;
use reyin_editor_core::screens::batch::data_step::{
    DataSummary, FileHint, PickedFile, ReadChoices, RowView,
};
use reyin_editor_core::screens::batch::map_step::{
    ColumnView, EditView, MappingDiff, MappingId, MappingSummary, MappingView, SaveOutcome,
};
use reyin_editor_core::screens::batch::preview_step::{
    DrawingAnswer, PlanRequest, PlanRow, PlanSummary, PrinterView, RowFilterView,
};
use reyin_editor_core::screens::batch::run_step::{
    BatchRef, FailedRowsOutcome, ResolveChoice, RunFilter, RunRow, RunStatus, StartOutcome,
};
use reyin_editor_core::screens::batch::template_step::{TemplateChoice, TemplateRanking};
use reyin_editor_core::screens::{
    ApiError, ApiErrorKind, BatchApi, BatchCapabilities, FileHandle, Page, PageRequest, PlanHandle,
    RecentBatch, TableHandle,
};
use std::rc::Rc;

/// The local adapter.
pub struct LocalBatchApi {
    pub(super) picker: Rc<dyn FilePicker>,
    files: PickedFiles,
    pub(super) data: DataHost,
    pub(super) templates: TemplateHost,
    mapping: MappingHost,
    pub(super) preview: PreviewHost,
    run: RunHost,
    pub(super) port: Rc<dyn ConfirmPort>,
    pub(super) packs: super::pack::PackHost,
    pub(super) queue: super::queue::QueueHost,
}

impl Default for LocalBatchApi {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalBatchApi {
    /// The adapter of this build: the native open dialog on the desktop (none elsewhere), the
    /// editor's library and the saved mappings of the data directory.
    #[must_use]
    pub fn new() -> Self {
        Self::with_engine(
            default_picker(),
            TemplateHost::native(),
            MappingHost::native(),
            Rc::new(Engine::native()),
        )
    }

    /// An adapter with its own picker and template host (tests).
    #[must_use]
    pub fn with(picker: Rc<dyn FilePicker>, templates: TemplateHost) -> Self {
        Self::with_mapping(picker, templates, MappingHost::new(None))
    }

    /// An adapter with its own picker, template host and saved mappings folder (tests).
    #[must_use]
    pub fn with_mapping(
        picker: Rc<dyn FilePicker>,
        templates: TemplateHost,
        mapping: MappingHost,
    ) -> Self {
        // No data directory: the preview's engine is unavailable (tests of the first steps).
        Self::with_engine(
            picker,
            templates,
            mapping,
            Rc::new(Engine::with(None, Rc::new(|_| reyin::Manager::builder()))),
        )
    }

    /// An adapter with its own picker, template host, saved mappings folder and engine (tests).
    #[must_use]
    pub fn with_engine(
        picker: Rc<dyn FilePicker>,
        templates: TemplateHost,
        mapping: MappingHost,
        engine: Rc<Engine>,
    ) -> Self {
        Self {
            picker,
            files: PickedFiles::new(),
            data: DataHost::new(),
            templates,
            mapping,
            preview: PreviewHost::new(Rc::clone(&engine)),
            packs: super::pack::PackHost::new(Rc::clone(&engine)),
            queue: super::queue::QueueHost::new(Rc::clone(&engine)),
            run: RunHost::new(engine, super::port(), default_saver(), Rc::new(NoDaemon)),
            port: super::port(),
        }
    }

    /// Ask `port` in place of the operating system's window, save failed rows through `saver` and
    /// read the background service's batches through `daemon`.
    pub fn set_ports(
        &mut self,
        port: Rc<dyn ConfirmPort>,
        saver: Rc<dyn FailedRowsSaver>,
        daemon: Rc<dyn DaemonBatches>,
    ) {
        self.run.set_ports(Rc::clone(&port), saver, daemon);
        self.port = port;
    }

    /// The preview side (the plan and its rows), inside this crate only.
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn preview(&self) -> &PreviewHost {
        &self.preview
    }

    /// The mapping host, for step 4 (the mapping, the defaults and the copies column), inside this
    /// crate only. Its calls that change the mapping are private to the host folder: only this
    /// adapter drives them, and what they do is read back from the committed mapping.
    #[must_use]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn mapping(&self) -> &MappingHost {
        &self.mapping
    }

    /// The template host, for step 3 (the declarations of the chosen template).
    #[must_use]
    pub fn templates(&self) -> &TemplateHost {
        &self.templates
    }
}

/// The formats the facade's `data` feature reads: CSV, TSV, JSON and NDJSON (spreadsheet
/// formats are off in this build).
fn formats() -> Vec<&'static str> {
    [Format::Csv, Format::Tsv, Format::Json, Format::Ndjson]
        .into_iter()
        .map(Format::as_str)
        .collect()
}

#[async_trait(?Send)]
impl BatchApi for LocalBatchApi {
    async fn capabilities(&self) -> Result<BatchCapabilities, ApiError> {
        Ok(BatchCapabilities { formats: formats() })
    }

    async fn pick_file(&self, hint: Option<FileHint>) -> Result<Option<PickedFile>, ApiError> {
        self.files.pick(self.picker.as_ref(), hint).await
    }

    async fn use_sample(&self, index: usize) -> Result<PickedFile, ApiError> {
        // Only a position in the host's own list is accepted; the name shown is the preset's.
        let preset = reyin_editor_core::library::sample_presets()
            .into_iter()
            .nth(index)
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        let bytes = preset
            .sample_data()
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        Ok(self
            .files
            .register_sample(&format!("{} sample data", preset.name), bytes))
    }

    async fn read_data(
        &self,
        file: FileHandle,
        choices: ReadChoices,
    ) -> Result<DataSummary, ApiError> {
        // A handle the picker did not make changes nothing: the job in hand keeps its state.
        if self.files.entry(file).is_none() {
            return Err(ApiError::new(ApiErrorKind::NotFound));
        }
        // A new file starts a new job: the old ranking and mapping are stale.
        self.templates.clear();
        self.mapping.clear();
        self.preview.clear();
        let summary = self.data.read_data(&self.files, file, choices).await?;
        // The new table is installed in the very step this answer comes back in. Reads can overlap,
        // so a ranking or a mapping made for another table meanwhile goes with the table it
        // replaces: a mapping is never held for a table the store no longer holds.
        self.templates.clear();
        self.mapping.clear();
        self.preview.clear();
        Ok(summary)
    }

    fn cancel_read(&self) {
        self.data.cancel_read();
    }

    async fn data_rows(
        &self,
        table: TableHandle,
        from_row: u64,
        page: PageRequest,
    ) -> Result<Page<RowView>, ApiError> {
        // The columns a secret variable reads are asked of the committed mapping in this very step:
        // there is no copy of the set that could be out of date.
        self.data
            .data_rows(table, from_row, page, &self.mapping.secret_columns())
    }

    async fn check_unchanged(&self, file: FileHandle) -> Result<(), ApiError> {
        data::check_unchanged(&self.files, file).await
    }

    async fn rank_templates(&self, table: TableHandle) -> Result<TemplateRanking, ApiError> {
        let held = self.data.table(table)?;
        let ranking = self.templates.rank(held).await;
        // The table may have been released or replaced while this ran: the answer is stale, and the
        // ranking the template host kept with it must not outlive the job.
        if self.data.table(table).is_err() {
            self.templates.clear();
            return Err(ApiError::new(ApiErrorKind::NotFound));
        }
        ranking
    }

    fn release_data(&self, table: TableHandle) {
        // Only the table the job holds can end it: a handle that is not the live one (an old one, a
        // made-up one) changes nothing, not the mapping and not the ranking.
        if let Some(file) = self.data.release_data(table) {
            self.templates.clear();
            self.mapping.clear();
            self.preview.clear();
            // The job ended: the table goes, and so does the path of the file it came from.
            self.files.forget(file);
        }
    }

    async fn propose_mapping(
        &self,
        table: TableHandle,
        template: TemplateChoice,
        saved: Option<MappingId>,
    ) -> Result<MappingView, ApiError> {
        let held = self.data.table(table)?;
        let decls = self
            .templates
            .variables_of(template.key)
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        let template_id = self
            .templates
            .template_id_of(template.key)
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        let recognised = self.templates.preset_id_of(template.key);
        // The mapping commits only while this is still the held table (checked with the commit).
        self.mapping
            .propose(
                Job {
                    table_id: table.id(),
                    table: held,
                    decls,
                    template_id,
                    recognised,
                },
                saved,
                &|id| self.data.is_held(id),
            )
            .await
    }

    async fn edit_mapping(&self, edits: &[EditView]) -> Result<MappingView, ApiError> {
        self.mapping.edit(edits).await
    }

    async fn mapping_columns(
        &self,
        variable: usize,
        query: Option<String>,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<ColumnView>, ApiError> {
        self.mapping.picker(variable, query, from, page)
    }

    async fn list_mappings(
        &self,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<MappingSummary>, ApiError> {
        self.mapping.list(from, page).await
    }

    async fn mapping_diff(&self, id: MappingId) -> Result<MappingDiff, ApiError> {
        self.mapping.diff(id)
    }

    async fn apply_mapping(&self, id: MappingId) -> Result<MappingView, ApiError> {
        self.mapping
            .apply(id, &|table| self.data.is_held(table))
            .await
    }

    async fn save_mapping(&self, name: String, replace: bool) -> Result<SaveOutcome, ApiError> {
        self.mapping.save(&name, replace).await
    }

    async fn list_printers(
        &self,
        look: bool,
        page: PageRequest,
    ) -> Result<Page<PrinterView>, ApiError> {
        self.preview.list_printers(look, page).await
    }

    async fn plan(&self, request: PlanRequest) -> Result<PlanSummary, ApiError> {
        let table_id = request.table.id();
        // A plan is for the table the job holds, with the mapping made for it.
        if !self.data.is_held(table_id) || !self.mapping.holds(table_id) {
            return Err(ApiError::new(ApiErrorKind::NotFound));
        }
        let epoch = self.mapping.epoch();
        self.preview
            .plan(
                &request,
                &|range, budget| self.mapping.plan_input(table_id, range, budget),
                &|| {
                    self.mapping
                        .template_id()
                        .and_then(|id| self.templates.document_of_id(&id))
                },
                &|| {
                    self.data.is_held(table_id)
                        && self.mapping.holds(table_id)
                        && self.mapping.epoch() == epoch
                },
                epoch,
            )
            .await
    }

    fn cancel_plan(&self) {
        self.preview.cancel_plan();
    }

    async fn plan_rows(
        &self,
        plan: PlanHandle,
        filter: RowFilterView,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<PlanRow>, ApiError> {
        self.preview
            .list(plan, filter, from, page, self.mapping.epoch())
    }

    async fn row_detail(&self, plan: PlanHandle, row_no: u64) -> Result<PlanRow, ApiError> {
        self.preview.row_detail(plan, row_no, self.mapping.epoch())
    }

    async fn row_drawing(
        &self,
        plan: PlanHandle,
        row_no: u64,
        draw_no: u64,
    ) -> Result<DrawingAnswer, ApiError> {
        self.preview
            .row_drawing(plan, row_no, draw_no, self.mapping.epoch())
            .await
    }

    fn release_plan(&self, plan: PlanHandle) {
        self.preview.release(plan);
    }

    fn release_engine(&self) {
        self.packs.leave();
        self.preview.drawing.drop_pack();
        self.preview.leave();
    }

    fn shutdown(&self) {
        self.preview.shutdown();
    }

    async fn start_batch(&self, plan: PlanHandle) -> Result<StartOutcome, ApiError> {
        let table_id = self
            .preview
            .table_of(plan)
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        if !self.data.is_held(table_id) || !self.mapping.holds(table_id) {
            return Err(ApiError::new(ApiErrorKind::NotFound));
        }
        let epoch = self.mapping.epoch();
        self.preview
            .start(
                plan,
                &|range, budget| self.mapping.plan_input(table_id, range, budget),
                &|| {
                    self.mapping
                        .template_id()
                        .and_then(|id| self.templates.document_of_id(&id))
                },
                &|| {
                    self.data.is_held(table_id)
                        && self.mapping.holds(table_id)
                        && self.mapping.epoch() == epoch
                },
                epoch,
                self.port.as_ref(),
                &self.run,
            )
            .await
    }

    async fn batch_status(&self, batch: BatchRef) -> Result<RunStatus, ApiError> {
        self.run.status(batch).await
    }

    async fn batch_rows(
        &self,
        batch: BatchRef,
        filter: RunFilter,
        from_row: u64,
        page: PageRequest,
    ) -> Result<Page<RunRow>, ApiError> {
        self.run.result_rows(batch, filter, from_row, page).await
    }

    async fn pause_batch(&self, batch: BatchRef) -> Result<RunStatus, ApiError> {
        self.run.pause(batch).await
    }

    async fn resume_batch(&self, batch: BatchRef) -> Result<RunStatus, ApiError> {
        self.run.resume(batch).await
    }

    async fn cancel_batch(&self, batch: BatchRef) -> Result<RunStatus, ApiError> {
        self.run.cancel(batch).await
    }

    async fn retry_batch(&self, batch: BatchRef) -> Result<RunStatus, ApiError> {
        self.run.retry(batch).await
    }

    async fn resolve_batch(
        &self,
        batch: BatchRef,
        choice: ResolveChoice,
    ) -> Result<Option<RunStatus>, ApiError> {
        self.run.resolve(batch, choice).await
    }

    async fn release_batch(&self, batch: BatchRef) -> Result<Option<RunStatus>, ApiError> {
        self.run.release(batch).await
    }

    async fn list_recent(
        &self,
        look: bool,
        page: PageRequest,
    ) -> Result<Page<RecentBatch>, ApiError> {
        self.run.recent(look, page).await
    }

    async fn save_failed_rows(&self, batch: BatchRef) -> Result<FailedRowsOutcome, ApiError> {
        self.run.save_failed(batch).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::pick::TestPicker;
    use reyin_editor_core::screens::batch::data_step::FormatChoice;
    use std::future::Future;

    fn run<F: Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("runtime")
            .block_on(future)
    }

    #[test]
    fn local_capabilities_name_the_text_formats() {
        let api = LocalBatchApi::new();
        let caps = run(api.capabilities()).expect("capabilities");
        assert_eq!(caps.formats, ["csv", "tsv", "json", "ndjson"]);
    }

    #[test]
    fn the_adapter_walks_the_two_steps_through_the_trait() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("orders.csv");
        std::fs::write(&path, "Name,City,Qty\nAlex,Rome,3\nRiley,Turin,1\n").expect("write");
        let picker = Rc::new(TestPicker::choosing(&path));
        let templates = TemplateHost::new(None, Rc::new(crate::host::templates::library_presets));
        let api = LocalBatchApi::with(picker.clone(), templates);
        let picked = run(api.pick_file(Some(FileHint::default())))
            .expect("ok")
            .expect("a file");
        let summary = run(api.read_data(picked.handle, ReadChoices::default())).expect("read");
        assert_eq!(summary.rows, 2);
        let page = run(api.data_rows(summary.table, 1, PageRequest::data(100))).expect("page");
        assert_eq!(page.items().len(), 1);
        assert_eq!(page.items()[0].label(), "row 2 (line 3)");
        run(api.check_unchanged(picked.handle)).expect("unchanged");
        let ranking = run(api.rank_templates(summary.table)).expect("ranking");
        assert!(
            ranking.templates_total > 0,
            "the editor ships templates with variables"
        );
        api.release_data(summary.table);
        assert!(run(api.data_rows(summary.table, 0, PageRequest::data(1))).is_err());
        assert!(run(api.rank_templates(summary.table)).is_err());
        // A cancelled dialog reads nothing.
        *picker.answer.borrow_mut() = None;
        assert!(run(api.pick_file(None)).expect("ok").is_none());
    }

    fn sample_api() -> LocalBatchApi {
        let templates = TemplateHost::new(None, Rc::new(crate::host::templates::library_presets));
        LocalBatchApi::with(Rc::new(TestPicker::cancelling()), templates)
    }

    #[test]
    fn every_preset_with_a_sample_loads_in_the_batch_job() {
        let api = sample_api();
        let offered = reyin_editor_core::library::sample_presets();
        assert!(!offered.is_empty(), "some presets carry samples");
        let with_sample = reyin_editor_core::library::builtin_presets()
            .iter()
            .filter(|p| !p.sample.is_empty())
            .count();
        assert_eq!(offered.len(), with_sample);
        for (index, preset) in offered.iter().enumerate() {
            let file =
                run(api.use_sample(index)).unwrap_or_else(|e| panic!("{}: {e:?}", preset.id));
            assert_eq!(file.name.as_str(), format!("{} sample data", preset.name));
            let summary = run(api.read_data(file.handle, ReadChoices::default()))
                .unwrap_or_else(|e| panic!("{}: {e:?}", preset.id));
            assert_eq!(summary.format, FormatChoice::Json, "{}", preset.id);
            assert_eq!(summary.rows, 1, "{}", preset.id);
            assert_eq!(summary.columns.len(), preset.sample.len(), "{}", preset.id);
            run(api.check_unchanged(file.handle)).expect("a sample never changes");
            run(api.rank_templates(summary.table))
                .unwrap_or_else(|e| panic!("{}: {e:?}", preset.id));
            api.release_data(summary.table);
        }
    }

    #[test]
    fn an_index_off_the_list_offers_no_sample() {
        let api = sample_api();
        let count = reyin_editor_core::library::sample_presets().len();
        for index in [count, count + 1, usize::MAX] {
            let error = run(api.use_sample(index)).expect_err("off the list");
            assert_eq!(error.kind, ApiErrorKind::NotFound, "{index}");
        }
    }
}
