//! In-memory implementations of [`BatchApi`] and [`AutomationApi`] for tests and for the
//! simulator. They answer from a script, keep a log of the calls they got, never touch the
//! network, a file or a timer, and can be seeded with hostile text so a screen test proves
//! the text stays inert.

use super::api::{
    ApiError, ApiErrorKind, ApiInfo, AutomationApi, BatchApi, BatchCapabilities, Cursor,
    DATA_PAGE_CAP, FileHandle, PLAN_ROW_PAGE_CAP, Page, PageRequest, PlanHandle, PrinterChoice,
    TableHandle,
};
use super::automation::answers::AnswersFake;
use super::automation::builder_api::BuilderFake;
use super::automation::connections::ConnectionsFake;
use super::automation::history::HistoryFake;
use super::automation::hub::HubFake;
use super::automation::import::ImportFake;
use super::automation::inbound::InboundFake;
use super::batch::data_step::{
    DataParts, DataSummary, FIRST_ROWS, FileHint, FormatChoice, HeaderChoice, HeaderWhy,
    PickedFile, ReadChoices, RowView,
};
use super::batch::map_step::{
    ColumnKind, ColumnView, Confidence, EditView, MappingDiff, MappingId, MappingSummary,
    MappingView, Problem, ProblemKind, RowParts, SamplesIn, SaveOutcome, VarKind, VariableRow,
};
use super::batch::preview_step::{
    CopiesSource, DrawingAnswer, DrawingReason, PlanRequest, PlanRow, PlanSummary, PrinterView,
    RowDrawing, RowFilterView, RowState, RowText,
};
use super::batch::run_step::{
    BatchRef, FailedRowsOutcome, PauseKind, ResolveChoice, RunCounts, RunFilter, RunPhase, RunRow,
    RunRowState, RunStatus, StartOutcome,
};
use super::batch::template_step::{
    MatchParts, PresetShape, PresetView, TemplateChoice, TemplateMatchView, TemplateOrigin,
    TemplateRanking,
};
use super::corpus::XSS_CORPUS;
use super::nav::RecentBatch;
use super::text::display_text;
use async_trait::async_trait;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

/// Which method a fake was asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    /// `BatchApi::capabilities`.
    BatchCapabilities,
    /// `AutomationApi::info`.
    AutomationInfo,
    /// `BatchApi::pick_file`; whether a hint was given.
    PickFile {
        /// Whether the screen passed a hint.
        with_hint: bool,
    },
    /// `BatchApi::use_sample`.
    UseSample,
    /// `BatchApi::read_data` with the choices.
    ReadData(ReadChoices),
    /// `BatchApi::cancel_read`.
    CancelRead,
    /// `BatchApi::data_rows` with the start and the page size asked.
    DataRows {
        /// The first row asked for.
        from_row: u64,
        /// The page size asked for.
        limit: u32,
    },
    /// `BatchApi::check_unchanged`.
    CheckUnchanged,
    /// `BatchApi::rank_templates`.
    RankTemplates,
    /// `BatchApi::release_data`.
    ReleaseData,
    /// `BatchApi::propose_mapping`; whether a saved mapping was given.
    ProposeMapping {
        /// Whether the screen passed a saved mapping.
        with_saved: bool,
    },
    /// `BatchApi::edit_mapping` with this many edits (the edits are in `FakeBatchApi::edit_log`).
    EditMapping {
        /// How many edits the call carried.
        count: usize,
    },
    /// `BatchApi::mapping_columns` for a variable, with the page size asked.
    MappingColumns {
        /// The variable's position.
        variable: usize,
        /// Whether a filter was typed (the text is in `FakeBatchApi::query_log`).
        filtered: bool,
        /// The page size asked for.
        limit: u32,
    },
    /// `BatchApi::list_mappings`.
    ListMappings,
    /// `BatchApi::mapping_diff`.
    MappingDiff(MappingId),
    /// `BatchApi::apply_mapping`.
    ApplyMapping(MappingId),
    /// `BatchApi::save_mapping`: whether replacing was asked for (the names are in
    /// `FakeBatchApi::save_log`).
    SaveMapping {
        /// Whether the call asked to replace.
        replace: bool,
    },
    /// `BatchApi::list_printers`; whether a look was asked for.
    ListPrinters {
        /// Whether the call asked the host to look for printers.
        look: bool,
    },
    /// `BatchApi::plan` (the request is in `FakeBatchApi::plan_log`).
    Plan,
    /// `BatchApi::cancel_plan`.
    CancelPlan,
    /// `BatchApi::plan_rows`.
    PlanRows {
        /// The filter asked for.
        filter: RowFilterView,
        /// The first row of the filter asked for.
        from: u64,
        /// The page size asked for.
        limit: u32,
    },
    /// `BatchApi::row_detail` for a row number.
    RowDetail(u64),
    /// `BatchApi::row_drawing` for a row number and a draw number.
    RowDrawing(u64, u64),
    /// `BatchApi::release_plan`.
    ReleasePlan,
    /// `BatchApi::release_engine`.
    ReleaseEngine,
    /// `BatchApi::start_batch`.
    StartBatch,
    /// `BatchApi::batch_status`.
    BatchStatus,
    /// `BatchApi::batch_rows`.
    BatchRows {
        /// The filter asked for.
        filter: RunFilter,
        /// The first row number asked for.
        from: u64,
        /// The page size asked for.
        limit: u32,
    },
    /// `BatchApi::pause_batch`.
    PauseBatch,
    /// `BatchApi::resume_batch`.
    ResumeBatch,
    /// `BatchApi::cancel_batch`.
    CancelBatch,
    /// `BatchApi::retry_batch`.
    RetryBatch,
    /// `BatchApi::resolve_batch` with the choice.
    ResolveBatch(ResolveChoice),
    /// `BatchApi::release_batch`.
    ReleaseBatch,
    /// `BatchApi::list_recent`; whether the journal may be opened.
    ListRecent {
        /// Whether the call asked the host to look in the journal.
        look: bool,
    },
    /// `BatchApi::save_failed_rows`.
    SaveFailedRows,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // A fake outlives a panicking test thread's guard; the data is still usable.
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A door a test holds shut to make a call of a fake wait (to test what happens when an answer
/// comes late). A call that is held polls as pending, waking itself, until the gate is opened.
#[derive(Clone, Debug, Default)]
pub struct Gate(Arc<AtomicBool>);

impl Gate {
    /// A closed gate.
    #[must_use]
    pub fn closed() -> Self {
        Self::default()
    }

    /// Let the held call go on.
    pub fn open(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    fn wait(&self) -> WaitFor {
        WaitFor(Arc::clone(&self.0), 0)
    }
}

/// How many times a held call is polled before the fake gives up: a test that never opens its gate
/// fails with a message instead of hanging.
const MAX_GATE_POLLS: u32 = 10_000;

struct WaitFor(Arc<AtomicBool>, u32);

impl Future for WaitFor {
    type Output = ();
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.0.load(Ordering::SeqCst) {
            return Poll::Ready(());
        }
        self.1 += 1;
        assert!(self.1 <= MAX_GATE_POLLS, "the gate was never opened");
        cx.waker().wake_by_ref();
        Poll::Pending
    }
}

/// The file the default fake "reads", and the table it "holds".
pub const FAKE_FILE: FileHandle = FileHandle::issue(1);
const FAKE_TABLE: TableHandle = TableHandle::issue(1);
/// How many rows the default fake table has.
pub const FAKE_ROWS: u64 = 142;

/// A scriptable [`BatchApi`]. It answers from scripted replies, keeps a log of its calls and
/// holds a small table in memory so `data_rows` pages like the real thing (never more than
/// [`DATA_PAGE_CAP`] rows).
pub struct FakeBatchApi {
    reply: Mutex<Result<BatchCapabilities, ApiError>>,
    pick: Mutex<Result<Option<PickedFile>, ApiError>>,
    read: Mutex<Result<DataSummary, ApiError>>,
    rows: Mutex<Vec<RowView>>,
    unchanged: Mutex<Result<(), ApiError>>,
    ranking: Mutex<Result<TemplateRanking, ApiError>>,
    pick_gate: Mutex<Option<Gate>>,
    ranking_gate: Mutex<Option<Gate>>,
    mapping: Mutex<Result<MappingView, ApiError>>,
    edited: Mutex<Option<Result<MappingView, ApiError>>>,
    columns: Mutex<Vec<ColumnView>>,
    saved: Mutex<Vec<MappingSummary>>,
    diff: Mutex<Result<MappingDiff, ApiError>>,
    applied: Mutex<Result<MappingView, ApiError>>,
    save: Mutex<Result<SaveOutcome, ApiError>>,
    mapping_gate: Mutex<Option<Gate>>,
    edit_gate: Mutex<Option<Gate>>,
    rows_gate: Mutex<Option<Gate>>,
    saved_error: Mutex<Option<ApiError>>,
    saved_gate: Mutex<Option<Gate>>,
    edit_log: Mutex<Vec<Vec<EditView>>>,
    query_log: Mutex<Vec<String>>,
    save_log: Mutex<Vec<String>>,
    printers: Mutex<Result<Vec<PrinterView>, ApiError>>,
    plan: Mutex<Result<PlanSummary, ApiError>>,
    plan_list: Mutex<Vec<PlanRow>>,
    drawing: Mutex<Option<DrawingAnswer>>,
    plan_gate: Mutex<Option<Gate>>,
    plan_log: Mutex<Vec<PlanRequest>>,
    run: RunFake,
    calls: Mutex<Vec<Call>>,
}

impl Default for FakeBatchApi {
    fn default() -> Self {
        Self::new()
    }
}

fn fake_rows(count: u64) -> Vec<RowView> {
    (1..=count)
        .map(|n| {
            RowView::new(
                n,
                n + 1,
                &[format!("A-{n}"), format!("Name {n}"), "1".to_owned()],
            )
        })
        .collect()
}

fn fake_summary(name: &str, columns: [&str; 3], rows: &[RowView]) -> DataSummary {
    DataSummary::from_parts(DataParts {
        table: FAKE_TABLE,
        file_name: name,
        format: FormatChoice::Csv,
        encoding: Some(if name == columns[0] { name } else { "utf-8" }),
        delimiter: None,
        unsure: None,
        header: HeaderChoice::Present,
        header_why: HeaderWhy::Default,
        header_needs_confirmation: false,
        rows: rows.len() as u64,
        columns: columns.to_vec(),
        size_bytes: 12_345,
        notes: Vec::new(),
        first_rows: rows.iter().take(FIRST_ROWS).cloned().collect(),
    })
}

fn fake_ranking(title: &str, preset: Option<&str>, missing: &str) -> TemplateRanking {
    fake_ranking_with(title, preset, missing, "100 \u{d7} 60 mm", "Gift tag")
}

/// [`fake_ranking`] with the size line and the second template's title given (the hostile fake puts
/// the corpus string in them too).
fn fake_ranking_with(
    title: &str,
    preset: Option<&str>,
    missing: &str,
    size: &str,
    second: &str,
) -> TemplateRanking {
    let view = |index: usize, title: &str, score: u16, preset: Option<PresetView>| {
        TemplateMatchView::new(
            index,
            MatchParts {
                title,
                origin: TemplateOrigin::Yours,
                size,
                score,
                ambiguous: false,
                variables_total: 3,
                found: if score >= 900 { 3 } else { 2 },
                missing: if score >= 900 { vec![] } else { vec![missing] },
                unused_columns: 0,
                preset,
            },
        )
    };
    let preset = preset.map(|n| PresetView::new(n, PresetShape::SameColumns, Some(3), 3));
    TemplateRanking::new(
        vec![view(0, title, 960, preset), view(1, second, 310, None)],
        2,
        0,
    )
}

/// The mapping the default fake proposes: three variables, every one with a column.
fn fake_mapping(name: &str) -> MappingView {
    let row =
        |index: usize, var: &str, column: (usize, &str), confidence, kind, samples: &[&str]| {
            VariableRow::new(RowParts {
                index,
                name: var,
                kind,
                required: true,
                bound: Some(column),
                confidence,
                samples: SamplesIn::Values(samples),
                problems: Vec::new(),
                default_text: None,
                locale: None,
                as_text: false,
                from_saved: false,
                column_hidden: false,
            })
        };
    MappingView::new(
        vec![
            row(
                0,
                name,
                (0, "Order number"),
                Confidence::Exact,
                VarKind::Text,
                &["A-1", "A-2"],
            ),
            row(
                1,
                "Name",
                (1, "Name"),
                Confidence::Exact,
                VarKind::Text,
                &["Name 1", "Name 2"],
            ),
            row(
                2,
                "Qty",
                (2, "Qty"),
                Confidence::Normalised,
                VarKind::Number,
                &["1"],
            ),
        ],
        3,
        0,
    )
}

/// The handle the fake's plan carries.
pub const FAKE_PLAN: PlanHandle = PlanHandle::issue(1);

/// The picture the fake draws: an 816 by 480 dot frame (100 by 60 mm at 203 dpi) with lines and a block, as a 1-bit PNG.
const FAKE_DRAWING_PNG: [u8; 300] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x03, 0x30, 0x00, 0x00, 0x01, 0xe0, 0x01, 0x00, 0x00, 0x00, 0x00, 0x52, 0xd2, 0xb5,
    0xb0, 0x00, 0x00, 0x00, 0xf3, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0xed, 0xd8, 0xb1, 0x09, 0x00,
    0x20, 0x10, 0x03, 0x40, 0x37, 0x70, 0x04, 0xf7, 0xdf, 0xd0, 0x4e, 0xb1, 0xb5, 0x10, 0x14, 0x5f,
    0x2c, 0x2e, 0x60, 0x7d, 0x8d, 0x10, 0xf2, 0x29, 0xc9, 0x7e, 0x4a, 0x7b, 0x90, 0x8a, 0xc1, 0x60,
    0x30, 0x18, 0x0c, 0x06, 0x83, 0xc1, 0x60, 0x30, 0x18, 0x0c, 0x06, 0x83, 0xc1, 0x60, 0x30, 0x18,
    0x4c, 0x3c, 0x73, 0x7c, 0x2c, 0xcf, 0x98, 0x68, 0xc6, 0x87, 0xc6, 0x60, 0x30, 0x18, 0x0c, 0x06,
    0x83, 0xc1, 0x60, 0x30, 0x18, 0xcc, 0x2f, 0x77, 0x01, 0xcc, 0x7b, 0xc6, 0x87, 0xc6, 0x60, 0x30,
    0x18, 0x0c, 0x06, 0x83, 0xc1, 0x60, 0x30, 0x18, 0x0c, 0x06, 0x83, 0xc1, 0x60, 0x30, 0x18, 0xcc,
    0xd7, 0xcc, 0xb8, 0x84, 0xcf, 0x0f, 0x83, 0xc1, 0x60, 0x30, 0x98, 0xfb, 0xb5, 0xb6, 0x84, 0x30,
    0x18, 0x0c, 0x06, 0x83, 0xd1, 0x9e, 0x18, 0x0c, 0x06, 0x83, 0xb1, 0x6f, 0x30, 0x18, 0x0c, 0x06,
    0x83, 0x51, 0xd2, 0x18, 0x0c, 0x06, 0x83, 0xb1, 0x6f, 0x30, 0x18, 0x0c, 0x06, 0x63, 0xdf, 0x60,
    0x30, 0x18, 0x0c, 0x06, 0xa3, 0x3d, 0x31, 0x18, 0x0c, 0x06, 0x63, 0xdf, 0x60, 0x30, 0x18, 0x0c,
    0xc6, 0xbe, 0x51, 0xd2, 0x18, 0x0c, 0x06, 0x83, 0xb1, 0x6f, 0x30, 0x18, 0x0c, 0x06, 0x63, 0xdf,
    0x60, 0x42, 0x99, 0x65, 0x30, 0x18, 0x0c, 0x06, 0x83, 0xc1, 0x60, 0x30, 0x18, 0x0c, 0x06, 0x83,
    0xc1, 0x60, 0x30, 0x18, 0x0c, 0x06, 0x83, 0xc1, 0x60, 0x30, 0x18, 0x0c, 0x06, 0x83, 0xc1, 0x60,
    0x30, 0x18, 0x0c, 0x06, 0x83, 0xc1, 0x60, 0x30, 0x18, 0x0c, 0x06, 0x83, 0xc1, 0x60, 0x30, 0x18,
    0x0c, 0x06, 0x83, 0xb9, 0xcb, 0xc8, 0x7e, 0x3a, 0x58, 0x4c, 0xf6, 0x9a, 0xb3, 0xa8, 0x17, 0x9a,
    0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

/// A small fixed drawing.
#[must_use]
pub fn fake_drawing() -> RowDrawing {
    RowDrawing {
        png: FAKE_DRAWING_PNG.to_vec(),
        width_px: 816,
        height_px: 480,
        dpi: 203,
        images_not_drawn: false,
        hidden_symbols: false,
    }
}

/// A plan of the fake's 142 rows, every one ready.
fn fake_plan_summary() -> PlanSummary {
    PlanSummary {
        handle: FAKE_PLAN,
        rows_in_file: FAKE_ROWS,
        selected: FAKE_ROWS,
        ready: FAKE_ROWS,
        attention: 0,
        invalid: 0,
        skipped: 0,
        labels: Some(FAKE_ROWS),
        printer: display_text("Warehouse thermal printer", 80),
        media: Some(display_text("100 x 60 mm", 40)),
        range: (1, FAKE_ROWS),
        range_chosen: false,
        copies: CopiesSource::Each(1),
        checked: true,
        blocking: Vec::new(),
        notices: Vec::new(),
        counters: Vec::new(),
        secret_present: false,
        masked_names: Vec::new(),
        same_problem: None,
    }
}

fn fake_plan_row(n: u64) -> PlanRow {
    PlanRow {
        row_no: n,
        line: n + 1,
        state: RowState::Ok,
        title: Some(display_text(&format!("Name {n}"), 80)),
        texts: vec![
            RowText::new("Order number", &format!("A-{n}")),
            RowText::new("Name", &format!("Name {n}")),
            RowText::new("Qty", "1"),
        ],
        issues: Vec::new(),
        copies: None,
    }
}

fn fake_plan_rows(count: u64) -> Vec<PlanRow> {
    (1..=count).map(fake_plan_row).collect()
}

/// A mapping whose every text is `text`: variable names, bound column names and samples (the
/// hostile fake; [`fake_mapping`] keeps its plain names for the ordinary fake).
fn hostile_mapping(text: &str) -> MappingView {
    let samples = [text, text];
    let row = |index: usize, kind, confidence| {
        VariableRow::new(RowParts {
            index,
            name: text,
            kind,
            required: true,
            bound: Some((index, text)),
            confidence,
            samples: SamplesIn::Values(&samples),
            problems: Vec::new(),
            default_text: None,
            locale: None,
            as_text: false,
            from_saved: false,
            column_hidden: false,
        })
    };
    MappingView::new(
        vec![
            row(0, VarKind::Text, Confidence::Exact),
            row(1, VarKind::Text, Confidence::Exact),
            row(2, VarKind::Number, Confidence::Normalised),
        ],
        3,
        0,
    )
}

/// The columns of the hostile fake: every name and sample is `text`.
fn hostile_columns(text: &str) -> Vec<ColumnView> {
    (0..3)
        .map(|i| {
            ColumnView::new(
                i,
                text,
                ColumnKind::Text,
                SamplesIn::Values(&[text, text]),
                false,
            )
        })
        .collect()
}

fn fake_columns(text: &str) -> Vec<ColumnView> {
    ["Order number", "Name", "Qty"]
        .iter()
        .enumerate()
        .map(|(i, n)| {
            ColumnView::new(
                i,
                if i == 0 { text } else { n },
                ColumnKind::Text,
                SamplesIn::Values(&["A-1", "A-2"]),
                false,
            )
        })
        .collect()
}

impl FakeBatchApi {
    /// A fake that reads the four text formats, has one 142-row file and two templates.
    #[must_use]
    pub fn new() -> Self {
        let rows = fake_rows(FAKE_ROWS);
        Self {
            reply: Mutex::new(Ok(BatchCapabilities {
                formats: vec!["csv", "tsv", "json", "ndjson"],
            })),
            pick: Mutex::new(Ok(Some(PickedFile {
                handle: FAKE_FILE,
                name: display_text("orders.csv", 80),
                size_bytes: Some(12_345),
            }))),
            read: Mutex::new(Ok(fake_summary(
                "orders.csv",
                ["Order number", "Name", "Qty"],
                &rows,
            ))),
            rows: Mutex::new(rows),
            unchanged: Mutex::new(Ok(())),
            ranking: Mutex::new(Ok(fake_ranking("Shipping label", None, "Gift note"))),
            pick_gate: Mutex::new(None),
            ranking_gate: Mutex::new(None),
            mapping: Mutex::new(Ok(fake_mapping("Order number"))),
            edited: Mutex::new(None),
            columns: Mutex::new(fake_columns("Order number")),
            saved: Mutex::new(vec![MappingSummary::readable(
                MappingId::issue(0),
                "Weekly orders",
                3,
                "2026-11-20",
                true,
            )]),
            diff: Mutex::new(Ok(MappingDiff::new(Vec::new()))),
            applied: Mutex::new(Ok(fake_mapping("Order number"))),
            save: Mutex::new(Ok(SaveOutcome::Saved)),
            mapping_gate: Mutex::new(None),
            edit_gate: Mutex::new(None),
            rows_gate: Mutex::new(None),
            saved_error: Mutex::new(None),
            saved_gate: Mutex::new(None),
            edit_log: Mutex::new(Vec::new()),
            query_log: Mutex::new(Vec::new()),
            save_log: Mutex::new(Vec::new()),
            printers: Mutex::new(Ok(vec![PrinterView::new(
                PrinterChoice::issue(0),
                "Warehouse thermal printer",
            )])),
            plan: Mutex::new(Ok(fake_plan_summary())),
            plan_list: Mutex::new(fake_plan_rows(FAKE_ROWS)),
            drawing: Mutex::new(None),
            plan_gate: Mutex::new(None),
            plan_log: Mutex::new(Vec::new()),
            run: RunFake::new(),
            calls: Mutex::new(Vec::new()),
        }
    }

    /// The scriptable part that answers step 5 (the start, a batch's status and rows).
    #[must_use]
    pub fn run(&self) -> &RunFake {
        &self.run
    }

    /// A fake with hostile text in every field a screen shows for steps 1 and 2: the file name,
    /// the column names, every cell, the template titles and sizes, the missing variable names
    /// and the saved mapping's name, one corpus string each.
    #[must_use]
    pub fn hostile(index: usize) -> Self {
        let text = XSS_CORPUS[index % XSS_CORPUS.len()];
        let fake = Self::new();
        let rows: Vec<RowView> = (1..=FAKE_ROWS)
            .map(|n| RowView::new(n, n + 1, &[text, text, text]))
            .collect();
        *lock(&fake.read) = Ok(fake_summary(text, [text, text, text], &rows));
        *lock(&fake.rows) = rows;
        *lock(&fake.pick) = Ok(Some(PickedFile {
            handle: FAKE_FILE,
            name: display_text(text, 80),
            size_bytes: Some(1),
        }));
        *lock(&fake.ranking) = Ok(fake_ranking_with(text, Some(text), text, text, text));
        // Step 3: the variable names, the column names, the samples, the saved mapping names and
        // the diff lines are the same string.
        let mut view = hostile_mapping(text);
        let mut problem = Problem::new(ProblemKind::RequiredUnmapped, true);
        problem = problem.with_detail(text);
        let mut parts = RowParts {
            index: 3,
            name: text,
            kind: VarKind::Text,
            required: true,
            bound: None,
            confidence: Confidence::None,
            samples: SamplesIn::Values(&[]),
            problems: vec![problem],
            default_text: Some(text),
            locale: None,
            as_text: false,
            from_saved: false,
            column_hidden: false,
        };
        parts.bound = Some((0, text));
        let two = [text, text];
        parts.samples = SamplesIn::Values(&two);
        view.variables.push(VariableRow::new(parts));
        *lock(&fake.mapping) = Ok(view.clone());
        *lock(&fake.applied) = Ok(view);
        *lock(&fake.columns) = hostile_columns(text);
        *lock(&fake.saved) = vec![MappingSummary::readable(
            MappingId::issue(0),
            text,
            3,
            text,
            true,
        )];
        let line = super::batch::map_step::DiffLine::new(text, Some(text), None);
        *lock(&fake.diff) = Ok(MappingDiff::new(line.into_iter().collect()));
        // Step 4: the printer, the media, the counter name, the variable names and values of every
        // row, the row titles and the problems' variable names are the same string.
        let mut summary = fake_plan_summary();
        summary.printer = display_text(text, 80);
        summary.media = Some(display_text(text, 40));
        summary.masked_names = vec![display_text(text, 80)];
        summary.counters = vec![super::batch::preview_step::CounterView {
            name: display_text(text, 80),
            first: Some(1),
            next_after: 143,
        }];
        summary.copies = CopiesSource::Column(display_text(text, 80));
        summary.blocking = vec![super::batch::preview_step::BlockingView::from_slug(
            "driver_not_automation_safe",
            Some(text),
        )];
        summary.notices = vec![super::batch::preview_step::NoticeView::from_slug(text)];
        *lock(&fake.plan) = Ok(summary);
        let hostile_rows: Vec<PlanRow> = (1..=FAKE_ROWS)
            .map(|n| PlanRow {
                row_no: n,
                line: n + 1,
                state: if n % 3 == 0 {
                    RowState::Invalid
                } else {
                    RowState::Ok
                },
                title: Some(display_text(text, 80)),
                texts: vec![RowText::new(text, text), RowText::masked(text)],
                issues: if n % 3 == 0 {
                    vec![super::batch::preview_step::RowIssueView::new(
                        super::batch::preview_step::IssueClass::Missing,
                        Some(text),
                        Some(text),
                    )]
                } else {
                    Vec::new()
                },
                copies: None,
            })
            .collect();
        *lock(&fake.plan_list) = hostile_rows;
        *lock(&fake.printers) = Ok(vec![PrinterView::new(PrinterChoice::issue(0), text)]);
        // Step 5: the title, the printer, the failure code and the recent titles carry the text.
        let mut status = RunStatus::new(
            FAKE_BATCH,
            text,
            RunPhase::Running,
            RunCounts {
                printed: 2,
                pending: 140,
                failed: 1,
                ..RunCounts::default()
            },
        );
        status.printer = Some(display_text(text, 80));
        *lock(&fake.run.status) = Ok(status);
        *lock(&fake.run.rows) = (1..=FAKE_ROWS)
            .map(|n| {
                RunRow::from_journal(
                    n,
                    Some(n + 1),
                    if n == 3 { "failed" } else { "pending" },
                    (n == 3).then_some(text),
                    None,
                )
            })
            .collect();
        *lock(&fake.run.recent) = vec![RecentBatch {
            batch: FAKE_BATCH,
            title: display_text(text, 200),
            phase: RunPhase::Paused,
            failed: 1,
        }];
        fake
    }

    /// Take the blocking finding off the plan (a printer that has not passed the hostile-value tests
    /// stops Print; a test that walks Print with hostile text uses a printer that has passed).
    pub fn clear_blocking(&self) {
        if let Ok(summary) = &mut *lock(&self.plan) {
            summary.blocking.clear();
        }
        // The hostile mapping holds one more required variable that nothing binds: it stops Next.
        for slot in [&self.mapping, &self.applied] {
            if let Ok(view) = &mut *lock(slot) {
                view.variables.pop();
            }
        }
    }

    /// Script the printer list.
    pub fn script_printers(&self, reply: Result<Vec<PrinterView>, ApiError>) {
        *lock(&self.printers) = reply;
    }

    /// Script the plan's answer.
    pub fn script_plan(&self, reply: Result<PlanSummary, ApiError>) {
        *lock(&self.plan) = reply;
    }

    /// Script the rows of the plan (every row of the file, in order; the fake filters them).
    pub fn script_plan_rows(&self, rows: Vec<PlanRow>) {
        *lock(&self.plan_list) = rows;
    }

    /// Script the answer of `row_drawing` (every row gets it); `None` goes back to the default: a
    /// small fixed picture for a row that prints, [`DrawingReason::NotPrinted`] for another.
    pub fn script_drawing(&self, answer: Option<DrawingAnswer>) {
        *lock(&self.drawing) = answer;
    }

    /// Hold the next plans until the gate is opened (to test a running plan and Cancel).
    pub fn hold_plan(&self) -> Gate {
        let gate = Gate::closed();
        *lock(&self.plan_gate) = Some(gate.clone());
        gate
    }

    /// The plan requests the fake got, oldest first.
    #[must_use]
    pub fn plan_requests(&self) -> Vec<PlanRequest> {
        lock(&self.plan_log).clone()
    }

    /// Script the next `capabilities` reply.
    pub fn script(&self, reply: Result<BatchCapabilities, ApiError>) {
        *lock(&self.reply) = reply;
    }

    /// Script the next `pick_file` reply (`Ok(None)` is a cancelled dialog).
    pub fn script_pick(&self, reply: Result<Option<PickedFile>, ApiError>) {
        *lock(&self.pick) = reply;
    }

    /// Script the next `read_data` reply.
    pub fn script_read(&self, reply: Result<DataSummary, ApiError>) {
        *lock(&self.read) = reply;
    }

    /// Replace the rows `data_rows` pages through.
    pub fn script_rows(&self, rows: Vec<RowView>) {
        *lock(&self.rows) = rows;
    }

    /// Script the next `check_unchanged` reply.
    pub fn script_unchanged(&self, reply: Result<(), ApiError>) {
        *lock(&self.unchanged) = reply;
    }

    /// Script the next `rank_templates` reply.
    pub fn script_ranking(&self, reply: Result<TemplateRanking, ApiError>) {
        *lock(&self.ranking) = reply;
    }

    /// Make `pick_file` wait (the dialog is open) until the returned gate is opened.
    pub fn hold_pick(&self) -> Gate {
        let gate = Gate::closed();
        *lock(&self.pick_gate) = Some(gate.clone());
        gate
    }

    /// Make `rank_templates` wait until the returned gate is opened (a slow ranking).
    pub fn hold_ranking(&self) -> Gate {
        let gate = Gate::closed();
        *lock(&self.ranking_gate) = Some(gate.clone());
        gate
    }

    /// Script the reply of `propose_mapping`.
    pub fn script_mapping(&self, reply: Result<MappingView, ApiError>) {
        *lock(&self.mapping) = reply;
    }

    /// Script the reply of every `edit_mapping` call (it defaults to the proposal).
    pub fn script_edit(&self, reply: Result<MappingView, ApiError>) {
        *lock(&self.edited) = Some(reply);
    }

    /// Replace the columns `mapping_columns` pages through.
    pub fn script_columns(&self, columns: Vec<ColumnView>) {
        *lock(&self.columns) = columns;
    }

    /// Replace the saved mappings `list_mappings` returns.
    pub fn script_saved(&self, saved: Vec<MappingSummary>) {
        *lock(&self.saved) = saved;
    }

    /// Script the reply of `mapping_diff`.
    pub fn script_diff(&self, reply: Result<MappingDiff, ApiError>) {
        *lock(&self.diff) = reply;
    }

    /// Script the reply of `apply_mapping`.
    pub fn script_applied(&self, reply: Result<MappingView, ApiError>) {
        *lock(&self.applied) = reply;
    }

    /// Script the reply of `save_mapping`.
    pub fn script_save(&self, reply: Result<SaveOutcome, ApiError>) {
        *lock(&self.save) = reply;
    }

    /// Make `propose_mapping` wait until the returned gate is opened (a slow proposal).
    pub fn hold_mapping(&self) -> Gate {
        let gate = Gate::closed();
        *lock(&self.mapping_gate) = Some(gate.clone());
        gate
    }

    /// Make `edit_mapping` wait until the returned gate is opened (a slow edit).
    pub fn hold_edit(&self) -> Gate {
        let gate = Gate::closed();
        *lock(&self.edit_gate) = Some(gate.clone());
        gate
    }

    /// Make `data_rows` wait until the returned gate is opened (a slow row page).
    pub fn hold_rows(&self) -> Gate {
        let gate = Gate::closed();
        *lock(&self.rows_gate) = Some(gate.clone());
        gate
    }

    /// Make every page of `list_mappings` after the first wait until the returned gate is opened.
    pub fn hold_saved_pages(&self) -> Gate {
        let gate = Gate::closed();
        *lock(&self.saved_gate) = Some(gate.clone());
        gate
    }

    /// Make `list_mappings` fail with `error` (`None` makes it work again).
    pub fn script_saved_error(&self, error: Option<ApiError>) {
        *lock(&self.saved_error) = error;
    }

    /// The edits of every `edit_mapping` call, oldest first.
    #[must_use]
    pub fn edit_log(&self) -> Vec<Vec<EditView>> {
        lock(&self.edit_log).clone()
    }

    /// The filters typed in the column picker, oldest first.
    #[must_use]
    pub fn query_log(&self) -> Vec<String> {
        lock(&self.query_log).clone()
    }

    /// The names of every `save_mapping` call, oldest first.
    #[must_use]
    pub fn save_log(&self) -> Vec<String> {
        lock(&self.save_log).clone()
    }

    /// The calls so far, oldest first.
    #[must_use]
    pub fn calls(&self) -> Vec<Call> {
        lock(&self.calls).clone()
    }

    fn log(&self, call: Call) {
        lock(&self.calls).push(call);
    }
}

#[async_trait(?Send)]
impl BatchApi for FakeBatchApi {
    async fn capabilities(&self) -> Result<BatchCapabilities, ApiError> {
        self.log(Call::BatchCapabilities);
        lock(&self.reply).clone()
    }

    async fn pick_file(&self, hint: Option<FileHint>) -> Result<Option<PickedFile>, ApiError> {
        self.log(Call::PickFile {
            with_hint: hint.is_some(),
        });
        let gate = lock(&self.pick_gate).clone();
        if let Some(gate) = gate {
            gate.wait().await;
        }
        lock(&self.pick).clone()
    }

    async fn use_sample(&self, _index: usize) -> Result<PickedFile, ApiError> {
        self.log(Call::UseSample);
        lock(&self.pick)
            .clone()?
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))
    }

    async fn read_data(
        &self,
        file: FileHandle,
        choices: ReadChoices,
    ) -> Result<DataSummary, ApiError> {
        self.log(Call::ReadData(choices));
        if file != FAKE_FILE {
            return Err(ApiError::new(ApiErrorKind::NotFound));
        }
        lock(&self.read).clone()
    }

    fn cancel_read(&self) {
        self.log(Call::CancelRead);
    }

    async fn data_rows(
        &self,
        table: TableHandle,
        from_row: u64,
        page: PageRequest,
    ) -> Result<Page<RowView>, ApiError> {
        self.log(Call::DataRows {
            from_row,
            limit: page.limit(),
        });
        let gate = lock(&self.rows_gate).clone();
        if let Some(gate) = gate {
            gate.wait().await;
        }
        if table != FAKE_TABLE {
            return Err(ApiError::new(ApiErrorKind::NotFound));
        }
        let rows = lock(&self.rows);
        // Never more than the screen cap, whatever was asked.
        let limit = page.limit().min(DATA_PAGE_CAP) as usize;
        let start = usize::try_from(from_row)
            .unwrap_or(usize::MAX)
            .min(rows.len());
        let items: Vec<RowView> = rows[start..].iter().take(limit).cloned().collect();
        let end = start + items.len();
        let next = (end < rows.len()).then(|| Cursor::new(end.to_string()));
        Ok(Page::new(
            items,
            PageRequest::data(page.limit()),
            next,
            Some(rows.len() as u64),
        ))
    }

    async fn check_unchanged(&self, file: FileHandle) -> Result<(), ApiError> {
        self.log(Call::CheckUnchanged);
        if file != FAKE_FILE {
            return Err(ApiError::new(ApiErrorKind::NotFound));
        }
        lock(&self.unchanged).clone()
    }

    async fn rank_templates(&self, table: TableHandle) -> Result<TemplateRanking, ApiError> {
        self.log(Call::RankTemplates);
        let gate = lock(&self.ranking_gate).clone();
        if let Some(gate) = gate {
            gate.wait().await;
        }
        if table != FAKE_TABLE {
            return Err(ApiError::new(ApiErrorKind::NotFound));
        }
        lock(&self.ranking).clone()
    }

    fn release_data(&self, _table: TableHandle) {
        self.log(Call::ReleaseData);
    }

    async fn propose_mapping(
        &self,
        table: TableHandle,
        _template: TemplateChoice,
        saved: Option<MappingId>,
    ) -> Result<MappingView, ApiError> {
        self.log(Call::ProposeMapping {
            with_saved: saved.is_some(),
        });
        let gate = lock(&self.mapping_gate).clone();
        if let Some(gate) = gate {
            gate.wait().await;
        }
        if table != FAKE_TABLE {
            return Err(ApiError::new(ApiErrorKind::NotFound));
        }
        lock(&self.mapping).clone()
    }

    async fn edit_mapping(&self, edits: &[EditView]) -> Result<MappingView, ApiError> {
        self.log(Call::EditMapping { count: edits.len() });
        lock(&self.edit_log).push(edits.to_vec());
        let gate = lock(&self.edit_gate).clone();
        if let Some(gate) = gate {
            gate.wait().await;
        }
        if edits.len() > super::api::MAX_MAPPING_EDITS {
            return Err(ApiError::new(ApiErrorKind::Limit));
        }
        let scripted = lock(&self.edited).clone();
        scripted.unwrap_or_else(|| lock(&self.mapping).clone())
    }

    async fn mapping_columns(
        &self,
        variable: usize,
        query: Option<String>,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<ColumnView>, ApiError> {
        self.log(Call::MappingColumns {
            variable,
            filtered: query.is_some(),
            limit: page.limit(),
        });
        if let Some(q) = &query {
            lock(&self.query_log).push(q.clone());
        }
        let columns = lock(&self.columns);
        let needle = query.map(|q| q.to_lowercase()).unwrap_or_default();
        let found: Vec<ColumnView> = columns
            .iter()
            .filter(|c| needle.is_empty() || c.name.as_str().to_lowercase().contains(&needle))
            .cloned()
            .collect();
        let total = found.len() as u64;
        let limit = page.limit().min(DATA_PAGE_CAP) as usize;
        let start = usize::try_from(from).unwrap_or(usize::MAX).min(found.len());
        let items: Vec<ColumnView> = found[start..].iter().take(limit).cloned().collect();
        let end = start + items.len();
        let next = (end < found.len()).then(|| Cursor::new(end.to_string()));
        Ok(Page::new(
            items,
            PageRequest::data(page.limit()),
            next,
            Some(total),
        ))
    }

    async fn list_mappings(
        &self,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<MappingSummary>, ApiError> {
        self.log(Call::ListMappings);
        if let Some(error) = lock(&self.saved_error).clone() {
            return Err(error);
        }
        let gate = lock(&self.saved_gate).clone();
        if let (Some(gate), true) = (gate, from > 0) {
            gate.wait().await;
        }
        let saved = lock(&self.saved).clone();
        let total = saved.len() as u64;
        let start = usize::try_from(from).unwrap_or(usize::MAX).min(saved.len());
        let limit = page.limit().min(DATA_PAGE_CAP) as usize;
        let items: Vec<MappingSummary> = saved[start..].iter().take(limit).cloned().collect();
        let end = start + items.len();
        let next = (end < saved.len()).then(|| Cursor::new(end.to_string()));
        Ok(Page::new(
            items,
            PageRequest::data(page.limit()),
            next,
            Some(total),
        ))
    }

    async fn mapping_diff(&self, id: MappingId) -> Result<MappingDiff, ApiError> {
        self.log(Call::MappingDiff(id));
        lock(&self.diff).clone()
    }

    async fn apply_mapping(&self, id: MappingId) -> Result<MappingView, ApiError> {
        self.log(Call::ApplyMapping(id));
        lock(&self.applied).clone()
    }

    async fn save_mapping(&self, name: String, replace: bool) -> Result<SaveOutcome, ApiError> {
        self.log(Call::SaveMapping { replace });
        lock(&self.save_log).push(name);
        lock(&self.save).clone()
    }

    async fn list_printers(
        &self,
        look: bool,
        page: PageRequest,
    ) -> Result<Page<PrinterView>, ApiError> {
        self.log(Call::ListPrinters { look });
        let printers = lock(&self.printers).clone()?;
        let total = printers.len() as u64;
        Ok(Page::new(
            printers,
            PageRequest::plan_rows(page.limit()),
            None,
            Some(total),
        ))
    }

    async fn plan(&self, request: PlanRequest) -> Result<PlanSummary, ApiError> {
        self.log(Call::Plan);
        lock(&self.plan_log).push(request);
        let gate = lock(&self.plan_gate).clone();
        if let Some(gate) = gate {
            gate.wait().await;
        }
        lock(&self.plan).clone()
    }

    fn cancel_plan(&self) {
        self.log(Call::CancelPlan);
    }

    async fn plan_rows(
        &self,
        plan: PlanHandle,
        filter: RowFilterView,
        from: u64,
        page: PageRequest,
    ) -> Result<Page<PlanRow>, ApiError> {
        self.log(Call::PlanRows {
            filter,
            from,
            limit: page.limit(),
        });
        if plan != FAKE_PLAN {
            return Err(ApiError::new(ApiErrorKind::NotFound));
        }
        let all = lock(&self.plan_list);
        let found: Vec<PlanRow> = all
            .iter()
            .filter(|r| match filter {
                RowFilterView::All => true,
                RowFilterView::Attention => r.state == RowState::Attention,
                RowFilterView::Invalid => r.state == RowState::Invalid,
                RowFilterView::Skipped => r.state == RowState::Skipped,
            })
            .map(|r| PlanRow {
                texts: Vec::new(),
                ..r.clone()
            })
            .collect();
        let total = found.len() as u64;
        let limit = page.limit().min(PLAN_ROW_PAGE_CAP) as usize;
        let start = usize::try_from(from).unwrap_or(usize::MAX).min(found.len());
        let items: Vec<PlanRow> = found[start..].iter().take(limit).cloned().collect();
        let end = start + items.len();
        let next = (end < found.len()).then(|| Cursor::new(end.to_string()));
        Ok(Page::new(
            items,
            PageRequest::plan_rows(page.limit()),
            next,
            Some(total),
        ))
    }

    async fn row_detail(&self, plan: PlanHandle, row_no: u64) -> Result<PlanRow, ApiError> {
        self.log(Call::RowDetail(row_no));
        if plan != FAKE_PLAN {
            return Err(ApiError::new(ApiErrorKind::NotFound));
        }
        lock(&self.plan_list)
            .iter()
            .find(|r| r.row_no == row_no)
            .cloned()
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))
    }

    async fn row_drawing(
        &self,
        plan: PlanHandle,
        row_no: u64,
        draw_no: u64,
    ) -> Result<DrawingAnswer, ApiError> {
        self.log(Call::RowDrawing(row_no, draw_no));
        if plan != FAKE_PLAN {
            return Err(ApiError::new(ApiErrorKind::NotFound));
        }
        if let Some(answer) = lock(&self.drawing).clone() {
            return Ok(answer);
        }
        let row = lock(&self.plan_list)
            .iter()
            .find(|r| r.row_no == row_no)
            .map(|r| r.state)
            .ok_or_else(|| ApiError::new(ApiErrorKind::NotFound))?;
        Ok(if row.prints() {
            DrawingAnswer::Drawn(fake_drawing())
        } else {
            DrawingAnswer::Reason(DrawingReason::NotPrinted)
        })
    }

    fn release_plan(&self, _plan: PlanHandle) {
        self.log(Call::ReleasePlan);
    }

    fn release_engine(&self) {
        self.log(Call::ReleaseEngine);
    }

    async fn start_batch(&self, _plan: PlanHandle) -> Result<StartOutcome, ApiError> {
        self.log(Call::StartBatch);
        self.run.wait_gate().await;
        self.run.next_start()
    }

    async fn batch_status(&self, _batch: BatchRef) -> Result<RunStatus, ApiError> {
        self.log(Call::BatchStatus);
        self.run.status()
    }

    async fn batch_rows(
        &self,
        _batch: BatchRef,
        filter: RunFilter,
        from_row: u64,
        page: PageRequest,
    ) -> Result<Page<RunRow>, ApiError> {
        self.log(Call::BatchRows {
            filter,
            from: from_row,
            limit: page.limit(),
        });
        Ok(self.run.rows_page(filter, from_row, page))
    }

    async fn pause_batch(&self, _batch: BatchRef) -> Result<RunStatus, ApiError> {
        self.log(Call::PauseBatch);
        self.run.change(|s| {
            s.phase = RunPhase::Paused;
            s.pause = Some(PauseKind::User);
        })
    }

    async fn resume_batch(&self, _batch: BatchRef) -> Result<RunStatus, ApiError> {
        self.log(Call::ResumeBatch);
        self.run.change(|s| {
            s.phase = RunPhase::Running;
            s.pause = None;
            s.doubtful = None;
        })
    }

    async fn cancel_batch(&self, _batch: BatchRef) -> Result<RunStatus, ApiError> {
        self.log(Call::CancelBatch);
        self.run.change(|s| {
            s.phase = RunPhase::Stopped;
            s.pause = None;
        })
    }

    async fn retry_batch(&self, _batch: BatchRef) -> Result<RunStatus, ApiError> {
        self.log(Call::RetryBatch);
        self.run.change(|s| {
            s.counts.pending += s.counts.failed;
            s.counts.failed = 0;
            s.phase = RunPhase::Running;
            s.pause = None;
        })
    }

    async fn resolve_batch(
        &self,
        _batch: BatchRef,
        choice: ResolveChoice,
    ) -> Result<Option<RunStatus>, ApiError> {
        self.log(Call::ResolveBatch(choice));
        if self.run.refuses() {
            return Err(ApiError::dialog_busy());
        }
        if self.run.declines() {
            return Ok(None);
        }
        self.run
            .change(|s| {
                s.counts.interrupted = 0;
                s.phase = RunPhase::Running;
                s.pause = None;
                s.doubtful = None;
            })
            .map(Some)
    }

    async fn release_batch(&self, _batch: BatchRef) -> Result<Option<RunStatus>, ApiError> {
        self.log(Call::ReleaseBatch);
        if self.run.refuses() {
            return Err(ApiError::dialog_busy());
        }
        if self.run.declines() {
            return Ok(None);
        }
        self.run.change(|s| s.phase = RunPhase::Running).map(Some)
    }

    async fn list_recent(
        &self,
        look: bool,
        page: PageRequest,
    ) -> Result<Page<RecentBatch>, ApiError> {
        self.log(Call::ListRecent { look });
        let all = lock(&self.run.recent).clone();
        let total = all.len() as u64;
        Ok(Page::new(all, page, None, Some(total)))
    }

    async fn save_failed_rows(&self, _batch: BatchRef) -> Result<FailedRowsOutcome, ApiError> {
        self.log(Call::SaveFailedRows);
        Ok(*lock(&self.run.saved))
    }
}

/// The scriptable part of [`FakeBatchApi`] that answers step 5: the start, one batch's status and
/// rows, its controls and the recent list. A control changes the status the way the engine would
/// (pause pauses, stop stops), so a screen test can press buttons and read the result.
pub struct RunFake {
    start: Mutex<Result<StartOutcome, ApiError>>,
    status: Mutex<Result<RunStatus, ApiError>>,
    rows: Mutex<Vec<RunRow>>,
    recent: Mutex<Vec<RecentBatch>>,
    saved: Mutex<FailedRowsOutcome>,
    decline: AtomicBool,
    busy: AtomicBool,
    gate: Mutex<Option<Gate>>,
}

/// The batch the fake's start creates.
pub const FAKE_BATCH: BatchRef = BatchRef::Local(1);

impl RunFake {
    fn new() -> Self {
        Self {
            start: Mutex::new(Ok(StartOutcome::Started {
                batch: FAKE_BATCH,
                created: true,
            })),
            status: Mutex::new(Ok(RunStatus::new(
                FAKE_BATCH,
                "orders.csv",
                RunPhase::Running,
                RunCounts {
                    printed: 83,
                    pending: 59,
                    ..RunCounts::default()
                },
            ))),
            rows: Mutex::new(fake_run_rows(FAKE_ROWS)),
            recent: Mutex::new(Vec::new()),
            saved: Mutex::new(FailedRowsOutcome::Saved(0)),
            decline: AtomicBool::new(false),
            busy: AtomicBool::new(false),
            gate: Mutex::new(None),
        }
    }

    /// Script the answer of the next starts.
    pub fn script_start(&self, reply: Result<StartOutcome, ApiError>) {
        *lock(&self.start) = reply;
    }

    /// Script the status every read answers with.
    pub fn script_status(&self, reply: Result<RunStatus, ApiError>) {
        *lock(&self.status) = reply;
    }

    /// Script the rows of the batch (all of them, in order; the fake filters and pages them).
    pub fn script_rows(&self, rows: Vec<RunRow>) {
        *lock(&self.rows) = rows;
    }

    /// Script the recent list.
    pub fn script_recent(&self, recent: Vec<RecentBatch>) {
        *lock(&self.recent) = recent;
    }

    /// Script what saving the failed rows answers.
    pub fn script_saved(&self, outcome: FailedRowsOutcome) {
        *lock(&self.saved) = outcome;
    }

    /// Make the gate refuse the native window: a resolve or a release answers `dialog_busy` and
    /// changes nothing (a window was just closed).
    pub fn refuse_confirmations(&self, refuse: bool) {
        self.busy.store(refuse, Ordering::SeqCst);
    }

    /// Make the native window "decline": a resolve or a release answers `None` and changes nothing.
    pub fn decline_confirmations(&self, decline: bool) {
        self.decline.store(decline, Ordering::SeqCst);
    }

    /// Hold the next starts until the gate is opened (to test a double press).
    pub fn hold_start(&self) -> Gate {
        let gate = Gate::closed();
        *lock(&self.gate) = Some(gate.clone());
        gate
    }

    async fn wait_gate(&self) {
        let gate = lock(&self.gate).clone();
        if let Some(gate) = gate {
            gate.wait().await;
        }
    }

    fn next_start(&self) -> Result<StartOutcome, ApiError> {
        lock(&self.start).clone()
    }

    fn status(&self) -> Result<RunStatus, ApiError> {
        lock(&self.status).clone()
    }

    fn refuses(&self) -> bool {
        self.busy.load(Ordering::SeqCst)
    }

    fn declines(&self) -> bool {
        self.decline.load(Ordering::SeqCst)
    }

    fn change(&self, f: impl FnOnce(&mut RunStatus)) -> Result<RunStatus, ApiError> {
        let mut status = lock(&self.status);
        if let Ok(s) = status.as_mut() {
            f(s);
            s.seq += 1;
        }
        status.clone()
    }

    fn rows_page(&self, filter: RunFilter, from_row: u64, page: PageRequest) -> Page<RunRow> {
        let all = lock(&self.rows);
        let found: Vec<RunRow> = all
            .iter()
            .filter(|r| match filter {
                RunFilter::All => true,
                RunFilter::Failures => {
                    matches!(r.state, RunRowState::Failed | RunRowState::Unknown)
                }
            })
            .filter(|r| r.row_no >= from_row)
            .cloned()
            .collect();
        let limit = page.limit().min(super::batch::run_step::RUN_PAGE) as usize;
        let more = found.len() > limit;
        let items: Vec<RunRow> = found.into_iter().take(limit).collect();
        let next = more
            .then(|| {
                items
                    .last()
                    .map(|r| Cursor::new((r.row_no + 1).to_string()))
            })
            .flatten();
        let total = all
            .iter()
            .filter(|r| match filter {
                RunFilter::All => true,
                RunFilter::Failures => {
                    matches!(r.state, RunRowState::Failed | RunRowState::Unknown)
                }
            })
            .count() as u64;
        Page::new(
            items,
            PageRequest::new(page.limit(), super::batch::run_step::RUN_PAGE),
            next,
            Some(total),
        )
    }
}

/// The rows of a fake batch: the first 83 sent, row 83 failed, the rest waiting.
fn fake_run_rows(count: u64) -> Vec<RunRow> {
    (1..=count)
        .map(|n| {
            let state = match n {
                1..=82 => "printed",
                83 => "failed",
                _ => "pending",
            };
            RunRow::from_journal(
                n,
                Some(n + 1),
                state,
                (n == 83).then_some("E_MEDIA_EMPTY"),
                None,
            )
        })
        .collect()
}

/// A scriptable [`AutomationApi`].
pub struct FakeAutomationApi {
    reply: Mutex<Result<ApiInfo, ApiError>>,
    calls: Mutex<Vec<Call>>,
    /// The hub area; each later area adds one field here.
    pub(crate) hub: HubFake,
    /// The flow builder area.
    pub(crate) builder: BuilderFake,
    /// The connections area.
    pub(crate) connections: ConnectionsFake,
    /// The inbound endpoints area.
    pub(crate) inbound: InboundFake,
    /// The run history area.
    pub(crate) history: HistoryFake,
    /// The answers to waiting runs.
    pub(crate) answers: AnswersFake,
    /// The import review, approval and export area.
    pub(crate) import: ImportFake,
}

impl Default for FakeAutomationApi {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeAutomationApi {
    /// A fake daemon that offers `flow`, `hooks` and `batch`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            reply: Mutex::new(Ok(ApiInfo::from_parts(
                "1.0",
                "fake",
                &["batch", "flow", "hooks"],
            ))),
            calls: Mutex::new(Vec::new()),
            hub: HubFake::default(),
            builder: BuilderFake::default(),
            connections: ConnectionsFake::default(),
            inbound: InboundFake::default(),
            history: HistoryFake::default(),
            answers: AnswersFake::default(),
            import: ImportFake::default(),
        }
    }

    /// The script and call log of the hub area.
    #[must_use]
    pub fn hub(&self) -> &HubFake {
        &self.hub
    }

    /// The script and call log of the flow builder area.
    #[must_use]
    pub fn builder(&self) -> &BuilderFake {
        &self.builder
    }

    /// The script and call log of the connections area.
    #[must_use]
    pub fn connections(&self) -> &ConnectionsFake {
        &self.connections
    }

    /// The script and call log of the inbound endpoints area.
    #[must_use]
    pub fn inbound(&self) -> &InboundFake {
        &self.inbound
    }

    /// The script and call log of the run history area.
    #[must_use]
    pub fn history(&self) -> &HistoryFake {
        &self.history
    }

    /// The script and call log of the answers to waiting runs.
    #[must_use]
    pub fn answers(&self) -> &AnswersFake {
        &self.answers
    }

    /// The script and call log of the import area.
    #[must_use]
    pub fn import(&self) -> &ImportFake {
        &self.import
    }

    /// A fake daemon that answers with an error of `kind`.
    #[must_use]
    pub fn failing(kind: ApiErrorKind) -> Self {
        let fake = Self::new();
        fake.script(Err(ApiError::new(kind)));
        fake
    }

    /// A fake whose reply carries hostile text in every field, one corpus string each.
    #[must_use]
    pub fn hostile(index: usize) -> Self {
        let text = XSS_CORPUS[index % XSS_CORPUS.len()];
        let fake = Self::new();
        fake.script(Ok(ApiInfo::from_parts(text, text, &[text, "flow"])));
        fake.hub.seed_hostile(text);
        fake.builder.seed_hostile(text);
        fake.connections.seed_hostile(text);
        fake.inbound.seed_hostile(text);
        fake.history.seed_hostile(text);
        fake.answers.seed_hostile(text);
        fake.import.seed_hostile(text);
        fake.hub.seed_hostile_hooks(text);
        fake
    }

    /// Script the next replies.
    pub fn script(&self, reply: Result<ApiInfo, ApiError>) {
        *lock(&self.reply) = reply;
    }

    /// The calls so far, oldest first.
    #[must_use]
    pub fn calls(&self) -> Vec<Call> {
        lock(&self.calls).clone()
    }
}

#[async_trait(?Send)]
impl AutomationApi for FakeAutomationApi {
    async fn info(&self) -> Result<ApiInfo, ApiError> {
        lock(&self.calls).push(Call::AutomationInfo);
        lock(&self.reply).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    /// Run a future that is ready at once (the fakes never wait).
    fn ready<F: Future>(future: F) -> F::Output {
        let mut future = pin!(future);
        let mut cx = Context::from_waker(Waker::noop());
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(value) => value,
            Poll::Pending => panic!("a fake never waits"),
        }
    }

    #[test]
    fn fake_automation_api_records_calls_and_returns_scripted_info() {
        let api = FakeAutomationApi::new();
        let info = ready(api.info()).expect("default reply");
        assert!(info.has_feature("flow"));
        api.script(Ok(ApiInfo::from_parts("1.1", "scripted", &["hooks"])));
        let info = ready(api.info()).expect("scripted reply");
        assert_eq!(info.daemon_version.as_str(), "scripted");
        assert!(!info.has_feature("flow"));
        api.script(Err(ApiError::new(ApiErrorKind::Busy)));
        assert_eq!(
            ready(api.info()).expect_err("scripted").kind,
            ApiErrorKind::Busy
        );
        assert_eq!(api.calls(), [Call::AutomationInfo; 3]);

        let batch = FakeBatchApi::new();
        assert!(
            ready(batch.capabilities())
                .expect("formats")
                .formats
                .contains(&"csv")
        );
        assert_eq!(batch.calls(), [Call::BatchCapabilities]);
    }

    #[test]
    fn a_hostile_fake_gives_only_clean_text() {
        for i in 0..XSS_CORPUS.len() {
            let info = ready(FakeAutomationApi::hostile(i).info()).expect("reply");
            for text in [&info.api_version, &info.daemon_version]
                .into_iter()
                .chain(info.features.iter())
            {
                assert!(!text.as_str().chars().any(char::is_control));
                assert!(text.chars() <= 64);
            }
        }
    }

    #[test]
    fn fake_batch_api_records_calls_and_scripts_replies() {
        let api = FakeBatchApi::new();
        // A cancelled dialog opens nothing: it is Ok(None) and no read follows.
        api.script_pick(Ok(None));
        assert_eq!(ready(api.pick_file(None)).expect("reply"), None);
        api.script_pick(Err(ApiError::new(ApiErrorKind::Unavailable)));
        assert_eq!(
            ready(api.pick_file(Some(FileHint::default())))
                .expect_err("scripted")
                .kind,
            ApiErrorKind::Unavailable
        );
        let picked = PickedFile {
            handle: FAKE_FILE,
            name: display_text("a.csv", 80),
            size_bytes: None,
        };
        api.script_pick(Ok(Some(picked.clone())));
        assert_eq!(ready(api.pick_file(None)).expect("a value"), Some(picked));

        let choices = ReadChoices {
            header: HeaderChoice::Auto,
            ..ReadChoices::default()
        };
        let summary = ready(api.read_data(FAKE_FILE, choices)).expect("default read");
        assert_eq!(summary.rows, FAKE_ROWS);
        assert_eq!(summary.table, FAKE_TABLE);
        // A handle the fake did not make is not found, like the host's.
        assert_eq!(
            ready(api.read_data(FileHandle::issue(99), choices))
                .expect_err("unknown")
                .kind,
            ApiErrorKind::NotFound
        );
        api.script_read(Err(ApiError::new(ApiErrorKind::Limit)));
        assert_eq!(
            ready(api.read_data(FAKE_FILE, choices))
                .expect_err("scripted")
                .kind,
            ApiErrorKind::Limit
        );
        api.cancel_read();
        ready(api.check_unchanged(FAKE_FILE)).expect("same");
        api.script_unchanged(Err(
            ApiError::new(ApiErrorKind::Refused).with_code(ApiError::CODE_FILE_CHANGED)
        ));
        assert_eq!(
            ready(api.check_unchanged(FAKE_FILE))
                .expect_err("changed")
                .code,
            Some("file_changed")
        );
        let ranking = ready(api.rank_templates(FAKE_TABLE)).expect("ranking");
        assert_eq!(ranking.matches.len(), 2);
        api.release_data(FAKE_TABLE);
        assert_eq!(
            api.calls(),
            [
                Call::PickFile { with_hint: false },
                Call::PickFile { with_hint: true },
                Call::PickFile { with_hint: false },
                Call::ReadData(choices),
                Call::ReadData(choices),
                Call::ReadData(choices),
                Call::CancelRead,
                Call::CheckUnchanged,
                Call::CheckUnchanged,
                Call::RankTemplates,
                Call::ReleaseData,
            ]
        );
    }

    #[test]
    fn data_rows_page_never_exceeds_cap() {
        let api = FakeBatchApi::new();
        api.script_rows((1..=1000).map(|n| RowView::new(n, n + 1, &["x"])).collect());
        for asked in [0, 1, 99, 100, 101, 1000, u32::MAX] {
            let page = ready(api.data_rows(FAKE_TABLE, 0, PageRequest::new(asked, u32::MAX)))
                .expect("a page");
            assert!(
                page.items().len() <= DATA_PAGE_CAP as usize,
                "asked {asked}"
            );
            assert!(!page.items().is_empty());
        }
        // Paging walks the whole table, a page at a time, and ends with no cursor.
        let mut from = 0u64;
        let mut seen = 0usize;
        loop {
            let page =
                ready(api.data_rows(FAKE_TABLE, from, PageRequest::data(100))).expect("a value");
            seen += page.items().len();
            assert_eq!(page.total, Some(1000));
            match page.next {
                Some(_) => from += 100,
                None => break,
            }
        }
        assert_eq!(seen, 1000);
        // Past the end is an empty page, and an unknown table is not found.
        assert!(
            ready(api.data_rows(FAKE_TABLE, 5000, PageRequest::data(10)))
                .expect("a value")
                .items()
                .is_empty()
        );
        assert_eq!(
            ready(api.data_rows(TableHandle::issue(7), 0, PageRequest::data(10)))
                .expect_err("unknown")
                .kind,
            ApiErrorKind::NotFound
        );
    }

    #[test]
    fn a_hostile_batch_fake_gives_only_clean_text() {
        for i in 0..XSS_CORPUS.len() {
            let api = FakeBatchApi::hostile(i);
            let summary = ready(api.read_data(FAKE_FILE, ReadChoices::default())).expect("a value");
            let rank = ready(api.rank_templates(FAKE_TABLE)).expect("a value");
            let mut texts: Vec<&crate::screens::DisplayText> = vec![&summary.file_name];
            texts.extend(summary.columns.iter());
            for row in &summary.first_rows {
                texts.extend(row.cells.iter());
            }
            for m in &rank.matches {
                texts.push(&m.title);
                texts.extend(m.missing.iter());
                if let Some(p) = &m.preset {
                    texts.push(&p.name);
                }
            }
            for t in texts {
                assert!(!t.as_str().chars().any(char::is_control));
                assert!(t.chars() <= 120);
            }
        }
    }
}
