//! Tests of step 4 in the host: the plan on a real engine with a simulated printer, the rows
//! it holds, the masks, the printer gate and the cancel. This file reads values on purpose (it plants
//! canaries and looks for them), so it is not scanned by the exposure gate's scan.

use super::batch::LocalBatchApi;
use super::engine::Engine;
use super::exposure::{PlanFault, SpecParts, map_for_plan};
use super::mapping::MappingHost;
use super::pick::TestPicker;
use super::templates::{LibrarySource, TemplateHost};
use reyin::batch::{MAX_ROW_PAGE, PlanOrigin};
use reyin::data::Budget;
use reyin::sim::{Emulator, SimDevice, SimProvider};
use reyin_editor_core::library::{PresetSource, builtin_presets};
use reyin_editor_core::screens::batch::data_step::ReadChoices;
use reyin_editor_core::screens::batch::map_step::EditView;
use reyin_editor_core::screens::batch::preview_step::{
    BlockingView, CODE_DATA_DIR_LOCKED, CODE_DEFAULT_UNFIT, CopiesSource, Gate, IssueClass,
    PlanRequest, PlanRow, PlanSummary, RowFilterView, RowState,
};
use reyin_editor_core::screens::batch::template_step::{TemplateChoice, TemplateKey};
use reyin_editor_core::screens::{
    ApiError, ApiErrorKind, BatchApi, PLAN_ROW_PAGE_CAP, PageRequest, PlanHandle, SERVICE_ROW_CAP,
    TableHandle,
};
use reyin_model::driver::{Confirmation, Driver, Identity, ProbeQuery, StatusParse, StatusQuery};
use reyin_model::label::LabelDocument;
use serde_json::{Value, json};
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn run<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(future)
}

/// A driver that has not passed the hostile-value test set: the ZPL driver with the default
/// (`false`) answer for `automation_safe`.
struct Unvetted(Arc<dyn Driver>);

impl Driver for Unvetted {
    fn id(&self) -> &'static str {
        self.0.id()
    }
    fn language(&self) -> reyin_model::document::Language {
        self.0.language()
    }
    fn capabilities(
        &self,
        profile: &reyin_model::device::DeviceProfile,
    ) -> reyin_model::capabilities::Capabilities {
        self.0.capabilities(profile)
    }
    fn native_copies(&self, profile: &reyin_model::device::DeviceProfile) -> bool {
        self.0.native_copies(profile)
    }
    fn printable_width(
        &self,
        profile: &reyin_model::device::DeviceProfile,
        options: &reyin_model::options::ResolvedOptions,
    ) -> Result<reyin_model::units::Dots, reyin_model::Error> {
        self.0.printable_width(profile, options)
    }
    fn new_job(
        &self,
        profile: &reyin_model::device::DeviceProfile,
        setup: &reyin_model::raster::JobSetup,
    ) -> Result<Box<dyn reyin_model::driver::JobEncoder>, reyin_model::Error> {
        self.0.new_job(profile, setup)
    }
    fn settings_commands(
        &self,
        profile: &reyin_model::device::DeviceProfile,
        options: &reyin_model::options::ResolvedOptions,
        out: &mut Vec<u8>,
    ) -> Result<(), reyin_model::Error> {
        self.0.settings_commands(profile, options, out)
    }
    fn status_query(&self) -> Option<StatusQuery> {
        self.0.status_query()
    }
    fn parse_status(&self, reply: &[u8]) -> Result<StatusParse, reyin_model::Error> {
        self.0.parse_status(reply)
    }
    fn probe(&self) -> Option<ProbeQuery> {
        self.0.probe()
    }
    fn parse_probe(&self, reply: &[u8]) -> Option<Identity> {
        self.0.parse_probe(reply)
    }
    fn confirmation(&self) -> Confirmation {
        self.0.confirmation()
    }
    fn calibrate_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.calibrate_commands(out)
    }
    fn identify_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.identify_commands(out)
    }
}

const HEADER: &str = "Name,Street,City,Postcode,Order,Qty,Code";

/// The variables of the test label: a required Postcode, a copies-like Qty and a secret Code.
fn variables() -> Value {
    json!([
        {"key": "name", "kind": {"type": "text", "maxLen": 60}, "label": "Name", "required": true},
        {"key": "street", "kind": {"type": "text", "maxLen": 60}, "label": "Street", "required": false},
        {"key": "city", "kind": {"type": "text", "maxLen": 60}, "label": "City", "required": false},
        {"key": "postcode", "kind": {"type": "text", "maxLen": 12}, "label": "Postcode", "required": true},
        {"key": "order", "kind": {"type": "text", "maxLen": 20}, "label": "Order", "required": false},
        {"key": "code", "kind": {"type": "secret"}, "label": "Pickup code", "required": false},
        {"key": "count", "kind": {"type": "number"}, "label": "Count", "required": false},
    ])
}

fn text_element(id: &str, text: &str) -> Value {
    json!({"type": "text", "id": id,
        "frame": {"x": 0, "y": 0, "w": 40000, "h": 10000},
        "text": text, "sizePt": 12, "weight": 400})
}

fn document(raw: bool) -> LabelDocument {
    let mut base: Value = serde_json::from_str(include_str!(
        "../../../reyin-templates/templates/samples/hello.json"
    ))
    .expect("sample");
    base["variables"] = variables();
    let mut elements = vec![
        text_element("who", "{{name}} {{street}} {{city}} {{postcode}} {{order}}"),
        text_element("pickup", "{{code}}"),
    ];
    if raw {
        elements.push(json!({"type": "raw-passthrough", "id": "raw", "frame": {"x": 0, "y": 0, "w": 1000, "h": 1000},
            "language": "zpl", "data": "^XA^XZ"}));
    }
    base["elements"] = Value::Array(elements);
    serde_json::from_value(base).expect("document")
}

fn library_of(doc: LabelDocument) -> LibrarySource {
    let base = builtin_presets()
        .into_iter()
        .find(|p| p.source == PresetSource::Template)
        .expect("a built-in template");
    Rc::new(move || {
        let mut t = base.clone();
        t.id = "user:1".into();
        t.name = "Shipping label".into();
        t.source = PresetSource::User;
        t.document = doc.clone();
        vec![t]
    })
}

thread_local! {
    /// Labels a second of the printer of the next rig (none: it prints at once).
    pub(super) static SLOW_PRINTER: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

struct Rig {
    _dir: tempfile::TempDir,
    provider: SimProvider,
    device: SimDevice,
    api: LocalBatchApi,
    engine: Rc<Engine>,
    table: TableHandle,
    printer: reyin_editor_core::screens::PrinterChoice,
}

impl Rig {
    fn plan_request(&self, copies: u32, first: Option<u32>, last: Option<u32>) -> PlanRequest {
        PlanRequest {
            table: self.table,
            printer: self.printer,
            copies,
            first_row: first,
            last_row: last,
            title: reyin_editor_core::screens::display_text("orders.csv", 80),
            header_confirmed: true,
        }
    }

    fn plan(&self, copies: u32, first: Option<u32>, last: Option<u32>) -> PlanSummary {
        run(self.api.plan(self.plan_request(copies, first, last))).expect("plan")
    }

    fn all_rows(&self, handle: PlanHandle, filter: RowFilterView) -> Vec<PlanRow> {
        let mut rows = Vec::new();
        let mut from = 0u64;
        loop {
            let page = run(self
                .api
                .plan_rows(handle, filter, from, PageRequest::plan_rows(100)))
            .expect("page");
            assert!(page.items().len() <= PLAN_ROW_PAGE_CAP as usize);
            from += page.items().len() as u64;
            rows.extend(page.items().iter().cloned());
            if page.next.is_none() || page.items().is_empty() {
                return rows;
            }
        }
    }
}

/// A world: the file, a sim printer and the steps 1 to 3 done (`edits` are step 3's).
fn rig_with(csv: &str, doc: LabelDocument, safe: bool, edits: &[EditView], header: bool) -> Rig {
    try_rig_with(csv, doc, safe, edits, header).expect("a rig")
}

/// [`rig_with`] that gives the error of a step instead of stopping (a file the reader refuses).
fn try_rig_with(
    csv: &str,
    doc: LabelDocument,
    safe: bool,
    edits: &[EditView],
    header: bool,
) -> Result<Rig, ApiError> {
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("orders.csv");
    std::fs::write(&path, csv).expect("write");
    let provider = SimProvider::new();
    let mut device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "s1");
    // A slow printer (the simulator's own clock only moves when the test advances it): the batch
    // is certainly still running when the test acts on it.
    if let Some(speed) = SLOW_PRINTER.with(std::cell::Cell::get) {
        device = device.with_print_speed(speed);
    }
    provider.add(device.clone());
    let transport = Arc::new(provider.clone());
    let data_dir = dir.path().join("data");
    let make: super::engine::MakeBuilder = Rc::new(move |d| {
        let mut builder = reyin::Manager::builder().data_dir(d);
        if safe {
            for driver in reyin::Drivers::all() {
                builder = builder.driver(driver);
            }
        } else {
            let zpl = reyin::Drivers::all()
                .into_iter()
                .find(|d| d.language() == reyin_model::document::Language::Zpl)
                .expect("the ZPL driver");
            builder = builder.driver(Arc::new(Unvetted(zpl)));
        }
        builder.transport(transport.clone())
    });
    let engine = Rc::new(Engine::with(Some(data_dir), make));
    let picker = Rc::new(TestPicker::choosing(&path));
    let api = LocalBatchApi::with_engine(
        picker,
        TemplateHost::new(None, library_of(doc)),
        MappingHost::new(None),
        Rc::clone(&engine),
    );
    api.preview().listen_for(Duration::from_millis(20));
    let picked = run(api.pick_file(None)).expect("pick").expect("file");
    let mut choices = ReadChoices::default();
    if !header {
        choices.header = reyin_editor_core::screens::batch::data_step::HeaderChoice::Absent;
    }
    let summary = run(api.read_data(picked.handle, choices))?;
    run(api.rank_templates(summary.table))?;
    let choice = TemplateChoice {
        key: TemplateKey::new(0),
        use_saved_mapping: false,
    };
    run(api.propose_mapping(summary.table, choice, None))?;
    if !edits.is_empty() {
        run(api.edit_mapping(edits))?;
    }
    let printers = run(api.list_printers(true, PageRequest::plan_rows(100)))?;
    let printer = printers.items().first().expect("a printer").choice;
    Ok(Rig {
        _dir: dir,
        provider,
        device,
        api,
        engine,
        table: summary.table,
        printer,
    })
}

fn rig(csv: &str) -> Rig {
    rig_with(csv, document(false), true, &[], true)
}

/// Six rows; row 4 has no postcode (a required value), the others are fine.
fn small() -> String {
    let mut s = format!("{HEADER}\n");
    for n in 1..=6 {
        let postcode = if n == 4 {
            String::new()
        } else {
            format!("0{n}000")
        };
        s.push_str(&format!(
            "Name {n},{n} Sample Street,Anytown,{postcode},A-{n},2,CANARY-code-{n}\n"
        ));
    }
    s
}

// ---- the plan -----------------------------------------------------------------------------------------

#[test]
fn plan_of_a_small_csv_counts_match() {
    let rig = rig(&small());
    let s = rig.plan(1, None, None);
    assert_eq!(
        (s.rows_in_file, s.selected, s.ready, s.invalid, s.skipped),
        (6, 6, 5, 1, 0)
    );
    assert!(s.checked && s.blocking.is_empty());
    assert_eq!(s.labels, Some(5), "one copy of each ready row");
    assert_eq!(s.copies, CopiesSource::Each(1));
    assert!(!s.printer.as_str().is_empty());
    assert!(s.media.is_some());
    // The data layer's finding is in plain words, with the variable's name.
    let invalid = rig.all_rows(s.handle, RowFilterView::Invalid);
    assert_eq!(invalid.len(), 1);
    assert_eq!(invalid[0].row_no, 4);
    assert_eq!(
        invalid[0].headline().as_str(),
        "Row 4: Postcode is missing."
    );
    assert_eq!(s.same_problem, None);
    // Copies of every row.
    let two = rig.plan(2, None, None);
    assert_eq!(two.labels, Some(10));
    assert_eq!(two.copies, CopiesSource::Each(2));
}

#[test]
fn the_range_leaves_rows_out() {
    let rig = rig(&small());
    let s = rig.plan(1, Some(2), Some(5));
    assert_eq!((s.selected, s.skipped, s.ready, s.invalid), (4, 2, 3, 1));
    assert!(s.range_chosen);
    assert_eq!(s.range, (2, 5));
    let skipped = rig.all_rows(s.handle, RowFilterView::Skipped);
    let numbers: Vec<u64> = skipped.iter().map(|r| r.row_no).collect();
    assert_eq!(numbers, [1, 6]);
    assert!(skipped.iter().all(|r| r.state == RowState::Skipped));
    // A range beyond the file is refused, with no text from the engine.
    let error = run(rig.api.plan(rig.plan_request(1, Some(50), None))).expect_err("refused");
    assert_eq!(error.kind, ApiErrorKind::Refused);
}

#[test]
fn rows_page_from_ready_records_in_order() {
    // The host's own rows and the engine's `ready_records()` agree, row for row and in order.
    let rig = rig(&small());
    let input = rig
        .api
        .mapping()
        .plan_input(rig.table.id(), None, Budget::default())
        .expect("input");
    let mapped = map_for_plan(&input).ok().expect("mapped");
    let doc = {
        let mut d = document(false);
        d.variables = super::exposure::template_variables(&input)
            .ok()
            .expect("vars");
        d
    };
    let running = run(rig.engine.get()).expect("engine");
    let printers = run(rig.api.list_printers(false, PageRequest::plan_rows(10))).expect("list");
    assert_eq!(printers.items().len(), 1);
    let printer = run(running_printer_id(&running));
    let (spec, mut rows) = mapped.into_spec(SpecParts {
        template: doc,
        printer,
        copies: 1,
        range: None,
        title: "t".into(),
        header_confirmed: true,
    });
    let plan = running
        .service()
        .plan_with_origin(spec, PlanOrigin::unattended(), Budget::default())
        .expect("plan");
    let engine_rows: Vec<u64> = plan.ready_records().map(|(n, _)| u64::from(n)).collect();
    rows.absorb_plan(&plan);
    // The run step plans again and compares these with the second plan's.
    assert_eq!(
        Some(rows.fingerprint().mapping_sha256.as_str()),
        plan.mapping_sha256()
    );
    assert_eq!(
        rows.fingerprint().source_sha256.as_deref(),
        plan.source_sha256()
    );
    assert!(!rows.fingerprint().mapping_sha256.is_empty());
    assert_eq!(rows.ready_row_numbers(), engine_rows);
    assert_eq!(engine_rows, [1, 2, 3, 5, 6]);
    // The pages come back in the file's order and never past the cap.
    let (page, total) = rows.page(RowFilterView::All, 0, 3);
    assert_eq!(total, 6);
    assert_eq!(page.iter().map(|r| r.row_no).collect::<Vec<_>>(), [1, 2, 3]);
    let (page, _) = rows.page(RowFilterView::All, 3, 100);
    assert_eq!(page.iter().map(|r| r.row_no).collect::<Vec<_>>(), [4, 5, 6]);
    // A row of a page carries its title, not its texts; the detail has them.
    assert!(page[0].texts.is_empty() && page[0].title.is_some());
    let detail = rows.detail(5).expect("row 5");
    assert_eq!(detail.texts.len(), 7);
    assert_eq!(detail.texts[3].name.as_str(), "Postcode");
    assert_eq!(detail.texts[3].value.as_str(), "05000");
    assert!(rows.detail(99).is_none());
}

fn running_printer_id(
    running: &Arc<super::engine::Running>,
) -> impl Future<Output = reyin_model::ids::PrinterId> + use<> {
    let id = running
        .manager()
        .printers()
        .expect("printers")
        .into_iter()
        .next()
        .expect("one printer")
        .id;
    async move { id }
}

// ---- the printer gate ---------------------------------------------------------------------------------

#[test]
fn blocked_plan_still_lists_invalid_rows_and_sample() {
    // The engine does no row work for a blocked plan: no ready row, no sample, no chunk. The host
    // keeps the data layer's findings and every row's text, and says the rows are not checked yet.
    let rig = rig_with(&small(), document(true), true, &[], true);
    let s = rig.plan(1, None, None);
    assert!(!s.checked);
    assert_eq!(s.blocking, [BlockingView::RawElement]);
    assert_eq!(Gate::of(&s), Gate::RawElement);
    assert_eq!(s.labels, None, "no label count is made up");
    assert_eq!((s.selected, s.ready, s.invalid), (6, 5, 1));
    let rows = rig.all_rows(s.handle, RowFilterView::All);
    assert_eq!(rows.len(), 6);
    assert_eq!(rows[3].state, RowState::Invalid);
    assert_eq!(rows[3].issues[0].class, IssueClass::Missing);
    assert!(
        rows.iter()
            .filter(|r| r.row_no != 4)
            .all(|r| r.state == RowState::Unchecked)
    );
    let detail = run(rig.api.row_detail(s.handle, 2)).expect("detail");
    assert_eq!(detail.texts[0].value.as_str(), "Name 2");
    // The invalid row still shows what the file said (no record was made for it).
    let invalid = run(rig.api.row_detail(s.handle, 4)).expect("detail");
    assert_eq!(invalid.texts[3].value.as_str(), "");
    assert_eq!(invalid.texts[0].value.as_str(), "Name 4");
}

#[test]
fn escape_only_printer_is_blocked_before_print_and_says_why() {
    let rig = rig_with(&small(), document(false), false, &[], true);
    let s = rig.plan(1, None, None);
    assert!(!s.checked);
    assert!(matches!(
        s.blocking.as_slice(),
        [BlockingView::DriverNotAutomationSafe(Some(_))]
    ));
    let gate = Gate::of(&s);
    assert!(matches!(gate, Gate::PrinterNotReady(Some(_))));
    assert!(
        gate.sentence()
            .expect("a sentence")
            .as_str()
            .contains("Batch printing is not available for this printer yet")
    );
    // Nothing was minted or started: the plan is a plan, and the host has no batch.
    assert_eq!(s.labels, None);
    let rows = rig.all_rows(s.handle, RowFilterView::All);
    assert_eq!(
        rows.iter()
            .filter(|r| r.state == RowState::Unchecked)
            .count(),
        5
    );
}

// ---- masks --------------------------------------------------------------------------------------------

/// The text of everything the page can be given for `rows`, as one string.
fn shown(summary: &PlanSummary, rows: &[PlanRow], details: &[PlanRow]) -> String {
    format!("{summary:?}{rows:?}{details:?}").to_lowercase()
}

#[test]
fn secret_values_are_masked_in_every_row_and_sample() {
    // The secret variable "Pickup code" reads the Code column; a plain text variable ("Order") is
    // also bound to it, so its values are the secret's too and must be masked as well.
    let order = 4; // variable positions: name 0, street 1, city 2, postcode 3, order 4, code 5
    let code_column = 6;
    let edits = [
        EditView::Bind {
            variable: 5,
            column: code_column,
        },
        EditView::BindAsText {
            variable: order,
            column: code_column,
        },
    ];
    let rig = rig_with(&small(), document(false), true, &edits, true);
    let s = rig.plan(1, None, None);
    assert!(s.secret_present);
    assert_eq!(s.masked_names.len(), 1);
    let rows = rig.all_rows(s.handle, RowFilterView::All);
    let mut details = Vec::new();
    for row in &rows {
        details.push(run(rig.api.row_detail(s.handle, row.row_no)).expect("detail"));
    }
    let text = shown(&s, &rows, &details);
    assert!(
        !text.contains("canary"),
        "a secret value reached the page: {text}"
    );
    for d in &details {
        let masked: Vec<&str> = d
            .texts
            .iter()
            .filter(|t| t.masked)
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(masked, ["Order", "Pickup code"], "row {}", d.row_no);
        assert!(
            d.texts
                .iter()
                .filter(|t| t.masked)
                .all(|t| t.value.as_str() == reyin_editor_core::screens::batch::preview_step::MASK)
        );
        // The title of a row never comes from a masked variable.
        assert!(
            !d.title
                .as_ref()
                .is_some_and(|t| t.as_str().to_lowercase().contains("canary"))
        );
    }
    // The engine's own sample (which the host never passes on) masks the secret's element; the
    // host does not rely on it, and no engine sample is part of any answer.
    assert!(!format!("{:?}", rig.api.preview().holds(s.handle.id())).contains("canary"));
    // An error never carries a value either.
    let error = run(rig.api.row_detail(s.handle, 999)).expect_err("not found");
    assert!(!format!("{error:?}").to_lowercase().contains("canary"));
}

#[test]
fn a_row_title_never_comes_from_a_masked_variable() {
    // The first variable (Name) reads the column the secret reads: it is masked, so the title of
    // every row falls to the next variable that is not, never to the canary.
    let edits = [
        EditView::Bind {
            variable: 5,
            column: 6,
        },
        EditView::BindAsText {
            variable: 0,
            column: 6,
        },
    ];
    let rig = rig_with(&small(), document(false), true, &edits, true);
    let s = rig.plan(1, None, None);
    let rows = rig.all_rows(s.handle, RowFilterView::All);
    assert_eq!(rows.len(), 6);
    for row in &rows {
        let title = row.title.as_ref().expect("a title").as_str().to_lowercase();
        assert!(!title.contains("canary"), "row {}: {title}", row.row_no);
        assert!(
            title.ends_with("sample street"),
            "row {}: {title}",
            row.row_no
        );
    }
    let detail = run(rig.api.row_detail(s.handle, 3)).expect("detail");
    assert!(detail.texts[0].masked, "Name reads the secret's column");
}

#[test]
fn a_copies_column_a_secret_reads_is_refused() {
    // Step 3 refuses the copies column a secret variable reads; the gate checks it again.
    let bind = [EditView::Bind {
        variable: 5,
        column: 5,
    }];
    let rig = rig_with(&small(), document(false), true, &bind, true);
    let refused = run(rig
        .api
        .edit_mapping(&[EditView::UseCopies { column: Some(5) }]))
    .expect_err("refused");
    assert_eq!(refused.code, Some(super::mapping::CODE_COPIES_SECRET));
    assert_eq!(rig.api.mapping().copies_column(), None);
    let mut input = rig
        .api
        .mapping()
        .plan_input(rig.table.id(), None, Budget::default())
        .expect("input");
    assert!(input.copies_column.is_none());
    // Even a snapshot that names the secret column as copies is refused by the gate, before any value.
    input.copies_column = Some(5);
    assert!(matches!(map_for_plan(&input), Err(PlanFault::CopiesSecret)));
}

#[test]
fn a_copies_column_gives_each_row_its_own_copies_and_no_total_from_a_secret() {
    let edits = [EditView::UseCopies { column: Some(5) }];
    let rig = rig_with(&small(), document(false), true, &edits, true);
    let s = rig.plan(1, None, None);
    // Five ready rows with two copies each.
    assert_eq!(s.labels, Some(10));
    assert_eq!(
        s.copies,
        CopiesSource::Column(reyin_editor_core::screens::display_text("Qty", 10))
    );
    let detail = run(rig.api.row_detail(s.handle, 1)).expect("detail");
    assert_eq!(detail.copies, Some(2));
}

// ---- typed texts, headers, big plans, cancel ---------------------------------------------------------

#[test]
fn a_typed_text_fills_a_variable_with_no_column_and_a_bad_one_is_refused() {
    // Postcode has no column in this file; a typed text fills it for every row.
    let csv = "Name,Street,City,Order,Code\nAlex,1 Street,Rome,A-1,x\nRiley,2 Street,Turin,A-2,y\n";
    let rig = rig_with(
        csv,
        document(false),
        true,
        &[EditView::SetDefault {
            variable: 3,
            text: Some("00100".into()),
        }],
        true,
    );
    let s = rig.plan(1, None, None);
    assert_eq!((s.ready, s.invalid), (2, 0));
    let detail = run(rig.api.row_detail(s.handle, 1)).expect("detail");
    assert_eq!(detail.texts[3].value.as_str(), "00100");
    // Longer than the variable allows (12 characters): the plan refuses it, with its code.
    let long = rig_with(
        csv,
        document(false),
        true,
        &[EditView::SetDefault {
            variable: 3,
            text: Some("0123456789012345".into()),
        }],
        true,
    );
    let error = run(long.api.plan(long.plan_request(1, None, None))).expect_err("refused");
    assert_eq!(error.code, Some(CODE_DEFAULT_UNFIT));
}

#[test]
fn a_headerless_file_names_its_columns_by_position() {
    // BA-27: a file read with "no column names" had "0 columns" on step 1.
    let dir = tempfile::tempdir().expect("dir");
    let path = dir.path().join("plain.csv");
    std::fs::write(&path, "Alex,Rome,3\nRiley,Turin,1\n").expect("write");
    let api = LocalBatchApi::with(
        Rc::new(TestPicker::choosing(&path)),
        TemplateHost::new(None, library_of(document(false))),
    );
    let picked = run(api.pick_file(None)).expect("ok").expect("file");
    let choices = ReadChoices {
        header: reyin_editor_core::screens::batch::data_step::HeaderChoice::Absent,
        ..ReadChoices::default()
    };
    let summary = run(api.read_data(picked.handle, choices)).expect("read");
    let names: Vec<&str> = summary.columns.iter().map(|c| c.as_str()).collect();
    assert_eq!(names, ["column_1", "column_2", "column_3"]);
    assert_eq!(summary.rows, 2);
    // The first rows of the summary have their cells too (the screen draws one per column).
    assert_eq!(summary.first_rows[0].cells.len(), 3);
    let page = run(api.data_rows(summary.table, 0, PageRequest::data(10))).expect("rows");
    assert_eq!(page.items()[0].cells.len(), 3);
    assert_eq!(page.items()[0].cells[0].as_str(), "Alex");
}

#[test]
fn plan_of_100000_rows_pages_without_copying() {
    let mut csv = String::with_capacity(8_000_000);
    csv.push_str(HEADER);
    csv.push('\n');
    for n in 1..=100_000u32 {
        // Every 1,000th row has no postcode.
        let postcode = if n % 1000 == 0 {
            String::new()
        } else {
            format!("{n:05}")
        };
        csv.push_str(&format!(
            "Name {n},{n} Sample Street,Anytown,{postcode},A-{n},1,CANARY-{n}\n"
        ));
    }
    let rig = rig(&csv);
    let started = Instant::now();
    let s = rig.plan(1, None, None);
    let elapsed = started.elapsed();
    eprintln!("100,000-row plan: {elapsed:?}");
    assert_eq!(
        (s.rows_in_file, s.selected, s.invalid, s.ready),
        (100_000, 100_000, 100, 99_900)
    );
    assert_eq!(s.labels, Some(99_900));
    // Generous bound: the plan is asynchronous and cancellable, this only catches a runaway.
    assert!(elapsed < Duration::from_secs(900), "{elapsed:?}");
    // Pages: first, middle, last; each at most the cap, the whole count stated, nothing else held
    // in the view-model.
    let paged = Instant::now();
    for from in [0u64, 50_000, 99_900] {
        let page = run(rig.api.plan_rows(
            s.handle,
            RowFilterView::All,
            from,
            PageRequest::plan_rows(u32::MAX),
        ))
        .expect("page");
        assert!(page.items().len() <= PLAN_ROW_PAGE_CAP as usize);
        assert_eq!(page.total, Some(100_000));
        assert_eq!(page.items()[0].row_no, from + 1);
    }
    let invalid = run(rig.api.plan_rows(
        s.handle,
        RowFilterView::Invalid,
        50,
        PageRequest::plan_rows(100),
    ))
    .expect("page");
    assert_eq!(invalid.items().len(), 50);
    assert_eq!(invalid.items()[0].row_no, 51_000);
    assert!(
        paged.elapsed() < Duration::from_secs(5),
        "{:?}",
        paged.elapsed()
    );
    let detail = run(rig.api.row_detail(s.handle, 77_777)).expect("detail");
    assert_eq!(detail.texts[0].value.as_str(), "Name 77777");
    assert!(detail.texts.iter().any(|t| t.masked));
}

#[test]
fn cancel_plan_stops_it() {
    let rig = rig(&small());
    let request = rig.plan_request(1, None, None);
    let (answer, ()) = run(async {
        // The first poll of the plan reaches its first wait; then Cancel is pressed.
        tokio::join!(rig.api.plan(request), async { rig.api.cancel_plan() })
    });
    let error = answer.expect_err("cancelled");
    assert_eq!(error.code, Some(super::preview::CODE_CANCELLED));
    // Nothing is held for the cancelled plan, and a new plan works.
    assert!(!rig.api.preview().holds(1));
    assert!(rig.plan(1, None, None).checked);
}

#[test]
fn the_plan_is_released_with_its_handle_and_with_the_table() {
    let rig = rig(&small());
    let s = rig.plan(1, None, None);
    assert!(rig.api.preview().holds(s.handle.id()));
    rig.api.release_plan(s.handle);
    let error = run(rig.api.row_detail(s.handle, 1)).expect_err("gone");
    assert_eq!(error.kind, ApiErrorKind::NotFound);
    let s = rig.plan(1, None, None);
    rig.api.release_data(rig.table);
    assert!(!rig.api.preview().holds(s.handle.id()));
    assert!(
        run(rig
            .api
            .plan_rows(s.handle, RowFilterView::All, 0, PageRequest::plan_rows(5)))
        .is_err()
    );
    // A plan for a table that is not held is refused.
    assert!(run(rig.api.plan(rig.plan_request(1, None, None))).is_err());
}

#[test]
fn service_row_cap_equals_the_services() {
    assert_eq!(SERVICE_ROW_CAP, MAX_ROW_PAGE);
    assert_eq!(PLAN_ROW_PAGE_CAP, SERVICE_ROW_CAP);
    const { assert!(reyin_editor_core::screens::ROW_PAGE_CAP > SERVICE_ROW_CAP) };
    assert_eq!(super::exposure::HELD_RECORDS_MAX_BYTES, 64 * 1024 * 1024);
}

#[test]
fn a_locked_data_directory_says_so_when_listing_printers() {
    let rig = rig(&small());
    // A second program takes the directory the engine does not hold yet: a new engine on the same
    // directory is locked while this rig's engine runs.
    let data_dir = rig._dir.path().join("data");
    let second = Engine::with(
        Some(data_dir),
        Rc::new(|d| reyin::Manager::builder().data_dir(d)),
    );
    let error: ApiError = run(second.get()).expect_err("locked");
    assert_eq!(error.code, Some(CODE_DATA_DIR_LOCKED));
    assert_eq!(error.kind, ApiErrorKind::Busy);
    // The rig's own engine is the holder and still works.
    assert!(rig.engine.is_running());
}

/// A CSV field: always quoted, so line breaks and quotes in the text stay in one cell.
fn field(text: &str) -> String {
    format!("\"{}\"", text.replace('"', "\"\""))
}

#[test]
fn hostile_file_through_the_real_adapter_is_inert() {
    // Every corpus string as the name, street, city, postcode and order of a row of a real file:
    // the file is read, mapped and planned on the real engine, and the rows and the detail come back
    // through the adapter; the screen that draws them must put none of it in a sink.
    use crate::screens::batch::preview_step::{PreviewScreen, PreviewStepView};
    use dioxus::prelude::*;
    use reyin_editor_core::screens::batch::preview_step::PreviewLoad;

    #[derive(Props, Clone, PartialEq)]
    struct Hostile {
        screen: PreviewScreen,
    }
    fn hostile(p: Hostile) -> Element {
        rsx! { PreviewStepView { file_name: reyin_editor_core::screens::display_text("f", 4), screen: p.screen, on_event: |_| {} } }
    }
    crate::corpus_harness::assert_raw_corpus_inert("a hostile file through the engine", |raw| {
        let f = field(raw);
        let csv =
            format!("{HEADER}\n{f},{f},{f},{f},{f},1,CANARY-1\n{f},{f},{f},,{f},1,CANARY-2\n");
        let mut screen = PreviewScreen::new();
        match try_rig_with(&csv, document(false), true, &[], true) {
            Ok(rig) => {
                if let Ok(summary) = run(rig.api.plan(rig.plan_request(1, None, None))) {
                    let rows = rig.all_rows(summary.handle, RowFilterView::All);
                    let detail = run(rig.api.row_detail(summary.handle, 1)).ok();
                    let invalid = run(rig.api.row_detail(summary.handle, 2)).ok();
                    screen.printers = run(rig.api.list_printers(false, PageRequest::plan_rows(10)))
                        .map(|p| p.items().to_vec())
                        .unwrap_or_default();
                    screen.printer = screen.printers.first().map(|p| p.choice);
                    screen.load = PreviewLoad::Ready(Box::new(summary));
                    screen.rows = rows;
                    screen.detail = detail.or(invalid);
                    screen.selected = screen.detail.as_ref().map(|d| d.row_no);
                }
            }
            // The reader refused the file (a NUL byte, say): the screen of the refusal is drawn.
            Err(error) => screen.load = PreviewLoad::Failed(error),
        }
        VirtualDom::new_with_props(hostile, Hostile { screen })
    });
}

// ---- further cases ----------------------------------------------------------------------------

#[test]
fn leaving_step_four_frees_the_data_folder_for_another_program() {
    // M1: the engine holds the data directory's lock only while something needs it.
    let rig = rig(&small());
    let s = rig.plan(1, None, None);
    assert!(rig.engine.is_running());
    let data_dir = rig._dir.path().join("data");
    let other = |dir: &std::path::Path| {
        reyin::blocking::Manager::from_builder(reyin::Manager::builder().data_dir(dir))
    };
    // While a plan is held the folder is taken: another manager (the background service) is refused.
    assert!(other(&data_dir).is_err(), "the engine holds the folder");
    // Leaving the step (Back, another step, the end of the workspace): the lock is free again.
    rig.api.release_engine();
    assert!(!rig.engine.is_running());
    assert!(
        run(rig.api.row_detail(s.handle, 1)).is_err(),
        "the plan went with it"
    );
    let service = other(&data_dir).expect("the folder is free");
    // The background service is up: the next plan says so instead of waiting for it.
    let error = run(rig.api.list_printers(false, PageRequest::plan_rows(10))).expect_err("locked");
    assert_eq!(error.code, Some(CODE_DATA_DIR_LOCKED));
    service.shutdown().expect("shutdown");
    drop(service);
    // Forward again builds the engine again, and a new file also lets go of it.
    assert!(rig.plan(1, None, None).checked);
    assert!(rig.engine.is_running());
    rig.api.release_data(rig.table);
    assert!(!rig.engine.is_running());
    other(&data_dir)
        .expect("free after the file was released")
        .shutdown()
        .expect("shutdown");
    // Safe twice, and before any plan.
    rig.api.release_engine();
    rig.api.release_engine();
}

#[test]
fn look_for_printers_cannot_switch_the_chosen_printer() {
    // M2: a printer keeps its number for the session, whatever order the next list comes in.
    let rig = rig(&small());
    let first = rig.printer;
    let id_before = rig.api.preview().id_of(first).expect("an id");
    // A second printer whose id sorts before the first one appears.
    rig.provider
        .add(SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "a0"));
    let page = run(rig.api.list_printers(true, PageRequest::plan_rows(10))).expect("list");
    assert_eq!(page.items().len(), 2);
    let numbers: Vec<u32> = page.items().iter().map(|p| p.choice.index()).collect();
    assert!(
        numbers.contains(&first.index()),
        "the first printer keeps its number"
    );
    assert_eq!(rig.api.preview().id_of(first), Some(id_before.clone()));
    let new = page
        .items()
        .iter()
        .map(|p| p.choice)
        .find(|c| *c != first)
        .expect("a new number");
    assert_ne!(rig.api.preview().id_of(new), Some(id_before));
    // A plan asked for with the old choice is for the old printer, and an unknown number is refused.
    assert!(rig.plan(1, None, None).checked);
    let error = run(rig.api.plan(PlanRequest {
        printer: reyin_editor_core::screens::PrinterChoice::issue(999),
        ..rig.plan_request(1, None, None)
    }))
    .expect_err("unknown");
    assert_eq!(error.code, Some(super::preview::CODE_NO_PRINTER));
    // Listing again, in any order, changes no number.
    let again = run(rig.api.list_printers(false, PageRequest::plan_rows(10))).expect("list");
    let mut a: Vec<u32> = again.items().iter().map(|p| p.choice.index()).collect();
    let mut b = numbers.clone();
    a.sort_unstable();
    b.sort_unstable();
    assert_eq!(a, b);
}

#[test]
fn a_plan_over_the_cap_is_refused_and_holds_nothing() {
    // M3: the size is looked at before the data layer builds a record, and nothing is kept.
    let rig = rig(&small());
    rig.api.preview().set_cap(200);
    let error = run(rig.api.plan(rig.plan_request(1, None, None))).expect_err("too large");
    assert_eq!(error.kind, ApiErrorKind::Limit);
    assert_eq!(
        error.code,
        Some(reyin_editor_core::screens::batch::preview_step::CODE_PLAN_TOO_LARGE)
    );
    assert!(!rig.api.preview().holds(1));
    assert!(
        run(rig.api.plan_rows(
            PlanHandle::issue(1),
            RowFilterView::All,
            0,
            PageRequest::plan_rows(5)
        ))
        .is_err()
    );
    // At the gate, two separate checks. The cells added up are looked at before `map` runs: with a
    // token that is already cancelled, a cap below the cells is `TooLarge` (the data layer never
    // started), and a cap above them reaches the data layer, which says `Cancelled`.
    let at = |cap: usize, cancelled: bool| {
        let token = reyin::data::CancelToken::new();
        let mut budget = Budget::default();
        if cancelled {
            token.cancel();
            budget.cancel = Some(token);
        }
        let mut input = rig
            .api
            .mapping()
            .plan_input(rig.table.id(), None, budget)
            .expect("input");
        input.cap = cap;
        map_for_plan(&input).err()
    };
    assert!(
        matches!(at(100, true), Some(PlanFault::TooLarge)),
        "before map"
    );
    // The text of the cells of the six rows (the file without its header line, its commas and its
    // line ends): the most the cells check lets through.
    let cells = small().len() - (HEADER.len() + 1) - 6 * 7;
    assert!(matches!(
        at(cells, true),
        Some(PlanFault::Data(reyin::data::DataError::Cancelled))
    ));
    // The records measured after `map` are refused when the cells were under the cap: a record holds
    // its keys too, so a cap as large as the whole file is still too small for them.
    assert!(
        matches!(at(cells, false), Some(PlanFault::TooLarge)),
        "after map"
    );
    assert!(at(super::exposure::HELD_RECORDS_MAX_BYTES, false).is_none());
    // With the cap back, the same plan works.
    rig.api
        .preview()
        .set_cap(super::exposure::HELD_RECORDS_MAX_BYTES);
    assert!(rig.plan(1, None, None).checked);
}

fn number_rig(csv: &str, text: Option<&str>) -> Rig {
    let edits: Vec<EditView> = text
        .map(|t| {
            vec![EditView::SetDefault {
                variable: 6,
                text: Some(t.to_owned()),
            }]
        })
        .unwrap_or_default();
    rig_with(csv, document(false), true, &edits, true)
}

#[test]
fn a_typed_number_is_converted_as_the_data_layer_does() {
    // M4: `10.0` is the integer 10 (as a cell of a column is), an integral value beyond i64 is
    // refused and never rounded.
    let without = "Name,Street,City,Postcode,Order,Code\nAlex,1 St,Rome,00100,A-1,x\n";
    let with = "Name,Street,City,Postcode,Order,Code,Count\nAlex,1 St,Rome,00100,A-1,x,10.0\n";
    // The column says how its numbers are written (a column of `10.0` asks once).
    let from_column = rig_with(
        with,
        document(false),
        true,
        &[EditView::SetLocale {
            variable: 6,
            locale: Some(reyin_editor_core::screens::batch::map_step::LocaleChoice::En),
        }],
        true,
    );
    let s = from_column.plan(1, None, None);
    let column = run(from_column.api.row_detail(s.handle, 1))
        .expect("detail")
        .texts[6]
        .value
        .as_str()
        .to_owned();
    assert_eq!(column, "10");
    for typed in ["10.0", "1e1", "10"] {
        let rig = number_rig(without, Some(typed));
        let s = rig.plan(1, None, None);
        let value = run(rig.api.row_detail(s.handle, 1)).expect("detail").texts[6]
            .value
            .as_str()
            .to_owned();
        assert_eq!(value, column, "typed `{typed}`");
    }
    // A fraction goes through f64, as a column's does.
    let rig = number_rig(without, Some("1.5"));
    let s = rig.plan(1, None, None);
    assert_eq!(
        run(rig.api.row_detail(s.handle, 1)).expect("detail").texts[6]
            .value
            .as_str(),
        "1.5"
    );
    // 21 digits, integral: refused as a cell would be.
    let big = number_rig(without, Some("123456789012345678901"));
    let error = run(big.api.plan(big.plan_request(1, None, None))).expect_err("unfit");
    assert_eq!(error.code, Some(CODE_DEFAULT_UNFIT));
    let words = number_rig(without, Some("ten"));
    let error = run(words.api.plan(words.plan_request(1, None, None))).expect_err("unfit");
    assert_eq!(error.code, Some(CODE_DEFAULT_UNFIT));
}

#[test]
fn a_newer_plan_cancels_the_older_one_and_only_it_is_held() {
    // L1: two plans overlap: the newest wins, the older ends as cancelled and stores nothing.
    let rig = rig(&small());
    let first = rig.plan_request(1, None, None);
    let second = rig.plan_request(2, None, None);
    let (a, b) = run(async { tokio::join!(rig.api.plan(first), rig.api.plan(second)) });
    let error = a.expect_err("the older plan is stopped");
    assert_eq!(error.code, Some(super::preview::CODE_CANCELLED));
    let newer = b.expect("the newer plan");
    assert_eq!(newer.labels, Some(10), "two copies of five rows");
    assert!(rig.api.preview().holds(newer.handle.id()));
    assert!(run(rig.api.row_detail(newer.handle, 1)).is_ok());
}

#[test]
fn a_plan_is_refused_after_the_mapping_changes() {
    // L2a: the masks of a held plan are those of the mapping it was made for.
    let rig = rig(&small());
    let s = rig.plan(1, None, None);
    assert!(run(rig.api.row_detail(s.handle, 1)).is_ok());
    run(rig.api.edit_mapping(&[EditView::Bind {
        variable: 5,
        column: 6,
    }]))
    .expect("edit");
    let error = run(rig.api.row_detail(s.handle, 1)).expect_err("stale");
    assert_eq!(error.kind, ApiErrorKind::NotFound);
    assert!(
        run(rig
            .api
            .plan_rows(s.handle, RowFilterView::All, 0, PageRequest::plan_rows(5)))
        .is_err()
    );
    // A new plan sees the new mask.
    let s = rig.plan(1, None, None);
    let detail = run(rig.api.row_detail(s.handle, 1)).expect("detail");
    assert!(detail.texts[5].masked);
}

#[test]
fn cancelling_a_large_plan_after_a_moment_ends_it_early() {
    // L5: the cancel arrives while the data layer or the engine is at work, not before it.
    let mut csv = String::from(HEADER);
    csv.push('\n');
    for n in 1..=30_000u32 {
        csv.push_str(&format!(
            "Name {n},{n} Street,Anytown,{n:05},A-{n},1,CANARY-{n}\n"
        ));
    }
    let rig = rig(&csv);
    let request = rig.plan_request(1, None, None);
    let (answer, ()) = run(async {
        tokio::join!(rig.api.plan(request), async {
            // Wait until the plan has handed its work to the engine, then cancel: no clock.
            rig.api.preview().plan_working.notified().await;
            rig.api.cancel_plan();
        })
    });
    let error = answer.expect_err("cancelled");
    assert_eq!(error.code, Some(super::preview::CODE_CANCELLED));
    // The engine itself stopped on the cancel: a plan that ran to the end (about a minute in a
    // build without optimisation) would come back whole and only then be dropped.
    assert_eq!(
        *rig.api.preview().engine_outcomes.borrow(),
        [(1, true)],
        "the engine ran the plan to its end"
    );
    assert!(!rig.api.preview().holds(1));
}

#[test]
fn an_older_plan_is_stopped_not_run_to_the_end() {
    // L1: the newer plan cancels the older one's token, so the older ends at once; if it only lost
    // the race at the end it would run for the whole minute of a plan of 30,000 rows.
    let mut csv = String::from(HEADER);
    csv.push('\n');
    for n in 1..=30_000u32 {
        csv.push_str(&format!(
            "Name {n},{n} Street,Anytown,{n:05},A-{n},1,CANARY-{n}\n"
        ));
    }
    let rig = rig(&csv);
    let older = rig.plan_request(1, None, None);
    let newer = rig.plan_request(1, Some(1), Some(10));
    let (a, b) = run(async {
        tokio::join!(rig.api.plan(older), async {
            // The older plan is at work in the engine before the newer one is asked for.
            rig.api.preview().plan_working.notified().await;
            rig.api.plan(newer).await
        })
    });
    assert_eq!(
        a.expect_err("stopped").code,
        Some(super::preview::CODE_CANCELLED)
    );
    let b = b.expect("the newer plan");
    assert_eq!(b.selected, 10);
    // The engine stopped the older plan on its token (it did not run to the end and lose the race
    // afterwards), and ran the newer one to its end.
    let outcomes = rig.api.preview().engine_outcomes.borrow().clone();
    assert!(outcomes.contains(&(1, true)), "{outcomes:?}");
    assert!(outcomes.contains(&(b.handle.id(), false)), "{outcomes:?}");
    assert!(rig.api.preview().holds(b.handle.id()));
}

#[test]
fn leaving_while_the_engine_is_first_built_releases_it() {
    // N1: a leave that comes during the build is not lost: the engine that finishes is let go of.
    let rig = rig(&small());
    rig.api.release_engine();
    assert!(!rig.engine.is_running());
    let data_dir = rig._dir.path().join("data");
    let (answer, ()) = run(async {
        tokio::join!(
            rig.api.list_printers(false, PageRequest::plan_rows(10)),
            async { rig.api.release_engine() }
        )
    });
    assert!(answer.is_err(), "the answer of a left step is not used");
    assert!(!rig.engine.is_running(), "the engine must not stay up");
    reyin::blocking::Manager::from_builder(reyin::Manager::builder().data_dir(&data_dir))
        .expect("the folder is free")
        .shutdown()
        .expect("shutdown");
    // The same for a plan: Cancel and leave while the engine is still being built.
    let request = rig.plan_request(1, None, None);
    let (answer, ()) = run(async {
        tokio::join!(rig.api.plan(request), async {
            rig.api.cancel_plan();
            rig.api.release_engine();
        })
    });
    assert!(answer.is_err());
    assert!(!rig.engine.is_running());
    // And a visit after that works.
    assert!(rig.plan(1, None, None).checked);
}

#[test]
fn a_new_file_lets_go_of_the_engine() {
    // N2: `read_data` of another file ends the plan and the engine (not only `release_data`).
    let rig = rig(&small());
    rig.plan(1, None, None);
    assert!(rig.engine.is_running());
    let picked = run(rig.api.pick_file(None)).expect("pick").expect("file");
    run(rig.api.read_data(picked.handle, ReadChoices::default())).expect("read");
    assert!(!rig.engine.is_running());
    let data_dir = rig._dir.path().join("data");
    reyin::blocking::Manager::from_builder(reyin::Manager::builder().data_dir(&data_dir))
        .expect("the folder is free after a new file")
        .shutdown()
        .expect("shutdown");
}

#[test]
fn a_comma_in_a_typed_number_is_refused() {
    // N3: `1,234` read with a point would be 1234: refused instead of a silent factor.
    let without = "Name,Street,City,Postcode,Order,Code\nAlex,1 St,Rome,00100,A-1,x\n";
    for typed in ["1,234", "1,5", "1.234,5"] {
        let rig = number_rig(without, Some(typed));
        let error = run(rig.api.plan(rig.plan_request(1, None, None))).expect_err("unfit");
        assert_eq!(error.code, Some(CODE_DEFAULT_UNFIT), "typed `{typed}`");
    }
}

#[cfg(test)]
mod run_tests;

#[cfg(test)]
mod drawing_tests;

#[test]
fn saved_printers_are_offered_in_the_batch_and_only_while_they_are_saved() {
    // Printers saved on the Print screen (a network address and a profile) are printers a batch
    // can choose, though no search ever finds them; one that cannot be printed to is left out; and
    // the engine's journal, which keeps what was registered, never becomes a second list: a printer
    // removed in Settings is gone from the batch.
    use crate::printer_picker::FIELD;
    let rig = rig(&small());
    let list = |rig: &Rig| {
        run(rig.api.list_printers(false, PageRequest::plan_rows(10)))
            .expect("list")
            .items()
            .iter()
            .map(|p| p.choice)
            .collect::<Vec<_>>()
    };
    let named = |rig: &Rig, id: &str| {
        list(rig)
            .into_iter()
            .find(|c| rig.api.preview().id_of(*c).is_some_and(|i| i.0 == id))
    };
    assert_eq!(
        list(&rig).len(),
        1,
        "only the found printer before anything is saved"
    );
    let first = format!("n|net-9100{FIELD}tcp{FIELD}127.0.0.1:9100{FIELD}zebra-zd421-203");
    let second = format!("n|net-9101{FIELD}tcp{FIELD}127.0.0.1:9101{FIELD}generic-tspl-203");
    let bluetooth = format!("b|ble-x{FIELD}ble{FIELD}AA:BB{FIELD}zebra-zd421-203");
    let unknown = format!("n|net-9102{FIELD}tcp{FIELD}127.0.0.1:9102{FIELD}no-such-profile");
    rig.api
        .preview()
        .use_saved_printers(vec![bluetooth, unknown, first.clone(), second.clone()]);
    assert_eq!(
        list(&rig).len(),
        3,
        "both saved network printers, not the other two"
    );
    assert_eq!(list(&rig).len(), 3, "listing again does not add them twice");
    let a = named(&rig, "tcp:127.0.0.1:9100").expect("the first saved printer");
    let b = named(&rig, "tcp:127.0.0.1:9101").expect("the second saved printer");
    assert_ne!(a, b);
    // The second saved printer is removed in Settings: the journal still holds it, the batch does not
    // offer it. The first one stays, and the found printer is not affected.
    rig.api.preview().use_saved_printers(vec![first]);
    assert_eq!(list(&rig).len(), 2);
    assert!(named(&rig, "tcp:127.0.0.1:9100").is_some());
    assert!(
        named(&rig, "tcp:127.0.0.1:9101").is_none(),
        "a removed printer is gone"
    );
    // And it comes back when it is saved again.
    rig.api.preview().use_saved_printers(vec![second]);
    assert!(named(&rig, "tcp:127.0.0.1:9101").is_some());
    assert!(named(&rig, "tcp:127.0.0.1:9100").is_none());
    rig.api.preview().use_saved_printers(Vec::new());
    assert_eq!(list(&rig).len(), 1, "nothing saved: only what was found");
}
