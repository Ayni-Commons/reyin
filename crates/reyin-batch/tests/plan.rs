//! Tests of planning: pre-validation, preview and value safety per row.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Waker};

use reyin_batch::{
    BatchConfig, BatchError, BatchPlan, BatchSpec, EditorTypedProof, IssueKind, LocalFileProof,
    PlanHost, PlanOrigin, RowQuantities, RowRange, TemplateRef, plan_batch,
};
use reyin_data::{
    Budget, CancelToken, ColumnBinding, ColumnMapping, ColumnRef, Format, Limits, MappedRecords,
    SourceInfo, TableBuilder, ValidateOptions, map,
};
use reyin_model::document::Language;
use reyin_model::ids::PrinterId;
use reyin_model::label::{
    Element, ElementCommon, GroupElement, LabelDocument, RawElement, VariableDecl, VariableKind,
};
use reyin_model::options::PrintOptions;
use reyin_model::{Error, ErrorCode};
use reyin_templates::{CounterSource, Engine, RenderContext};
use serde_json::{Value, json};
use time::macros::datetime;
use time_tz::{Offset, TimeZone};

fn block_on<F: Future>(f: F) -> F::Output {
    let mut f = pin!(f);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

#[derive(Default)]
struct Host {
    safe: bool,
    counters: BTreeMap<String, i64>,
    preflights: AtomicUsize,
    fail_automation_query: bool,
    max_window_labels: AtomicUsize,
    windows: AtomicUsize,
}

impl PlanHost for Host {
    fn window_resolved(&self, _rows: usize, labels: u32) {
        self.windows.fetch_add(1, Ordering::SeqCst);
        self.max_window_labels
            .fetch_max(labels as usize, Ordering::SeqCst);
    }
    async fn automation_safe(&self, _: &PrinterId) -> Result<bool, Error> {
        if self.fail_automation_query {
            return Err(Error::new(ErrorCode::EPrinterNotFound, "gone"));
        }
        Ok(self.safe)
    }
    async fn peek_counters(&self, _: &str) -> Result<BTreeMap<String, i64>, Error> {
        Ok(self.counters.clone())
    }
    async fn preflight_label(
        &self,
        _: &PrinterId,
        _: &LabelDocument,
        label: &LabelDocument,
        _: &PrintOptions,
    ) -> Result<(), Error> {
        self.preflights.fetch_add(1, Ordering::SeqCst);
        let text = texts(label).join("|");
        if text.contains("[qr]") {
            return Err(Error::new(ErrorCode::EQrDoesNotFit, "module 0.2 mm"));
        }
        if text.contains("[gone]") {
            return Err(Error::new(ErrorCode::EPrinterNotFound, "gone"));
        }
        if text.contains("[wide]") {
            return Err(Error::new(ErrorCode::EUnsupportedOption, "too wide"));
        }
        Ok(())
    }
}

/// A host that answers nothing about drivers: the trait defaults apply.
struct SilentHost;
impl PlanHost for SilentHost {
    async fn peek_counters(&self, _: &str) -> Result<BTreeMap<String, i64>, Error> {
        Ok(BTreeMap::new())
    }
    async fn preflight_label(
        &self,
        _: &PrinterId,
        _: &LabelDocument,
        _: &LabelDocument,
        _: &PrintOptions,
    ) -> Result<(), Error> {
        Ok(())
    }
}

fn texts(doc: &LabelDocument) -> Vec<String> {
    doc.elements
        .iter()
        .filter_map(|e| match e {
            Element::Text(t) => Some(t.text.clone()),
            _ => None,
        })
        .collect()
}

fn frame() -> Value {
    json!({"x": 0, "y": 0, "w": 40000, "h": 10000})
}

fn text_el(id: &str, text: &str) -> Value {
    json!({"type": "text", "id": id, "frame": frame(), "text": text, "sizePt": 12, "weight": 400})
}

fn template(variables: Value, elements: Vec<Value>) -> LabelDocument {
    let mut base: Value = serde_json::from_str(include_str!(
        "../../reyin-templates/templates/samples/hello.json"
    ))
    .unwrap();
    base["variables"] = variables;
    base["elements"] = Value::Array(elements);
    serde_json::from_value(base).unwrap()
}

fn vars() -> Value {
    json!([
        {"key": "name", "kind": {"type": "text", "maxLen": 40}, "label": "n", "required": false},
        {"key": "note", "kind": {"type": "multiline"}, "label": "n", "required": false},
        {"key": "pw", "kind": {"type": "secret"}, "label": "p", "required": false},
    ])
}

fn hello_plain() -> LabelDocument {
    let mut v = vars();
    v.as_array_mut().unwrap().pop();
    template(v, vec![text_el("greeting", "Hello, {{name}}!")])
}

fn hello() -> LabelDocument {
    template(vars(), vec![text_el("greeting", "Hello, {{name}}!")])
}

fn common(id: &str) -> ElementCommon {
    serde_json::from_value(json!({"id": id, "frame": {"x": 0, "y": 0, "w": 1000, "h": 1000}}))
        .unwrap()
}

fn raw(id: &str) -> Element {
    Element::RawPassthrough(RawElement {
        common: common(id),
        language: Language::Zpl,
        data: "^XA^XZ".into(),
    })
}

/// `n` valid rows whose `name` is `row<i>`; the source has no reader provenance.
fn records(n: usize, trusted: bool) -> MappedRecords {
    let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
    b.headers(["name"]).unwrap();
    for i in 0..n {
        b.push_text_row(i as u64 + 2, [format!("row{}", i + 1)])
            .unwrap();
    }
    let decl = VariableDecl {
        key: "name".into(),
        kind: VariableKind::Text { max_len: Some(40) },
        label: "n".into(),
        required: false,
        default: None,
    };
    let mapping = ColumnMapping::new(vec![ColumnBinding::new(
        "name",
        ColumnRef::ByHeader("name".into()),
    )]);
    let mut o = ValidateOptions::default();
    o.untrusted = !trusted;
    map(&b.finish(), &mapping, &[decl], &o).unwrap()
}

fn spec_with(doc: LabelDocument, recs: MappedRecords) -> BatchSpec {
    BatchSpec::new(
        TemplateRef::Document(Box::new(doc)),
        recs,
        PrinterId("p".into()),
    )
}

fn spec(doc: LabelDocument, n: usize) -> BatchSpec {
    spec_with(doc, records(n, false))
}

fn set(spec: &mut BatchSpec, row: usize, key: &str, v: Value) {
    spec.records.records[row].insert(key.into(), v);
}

fn run(host: &Host, s: BatchSpec) -> Result<BatchPlan, BatchError> {
    run_origin(host, s, PlanOrigin::unattended())
}

fn run_origin(host: &Host, s: BatchSpec, o: PlanOrigin) -> Result<BatchPlan, BatchError> {
    block_on(plan_batch(
        host,
        &Engine::new(),
        s,
        &BatchConfig::default(),
        o,
        &Budget::default(),
    ))
}

fn safe() -> Host {
    Host {
        safe: true,
        ..Host::default()
    }
}

fn all_messages(plan: &BatchPlan) -> String {
    let p = plan.preview();
    let mut s = format!("{plan:?}");
    for r in &p.invalid_rows {
        s.push_str(&format!(
            "{} {:?} {}\n",
            r.row_no, r.issue.code, r.issue.message
        ));
    }
    s
}

// ---- control characters (single policy) --------------------------------------------

#[test]
fn control_char_policy_rejects_c0_c1_nul() {
    let mut s = spec(hello_plain(), 70);
    let mut bad = Vec::new();
    for (i, cp) in (0u32..=0x1f).chain(0x7f..=0x9f).enumerate() {
        if cp == 9 {
            continue;
        }
        let c = char::from_u32(cp).unwrap();
        set(&mut s, i, "name", json!(format!("a{c}b")));
        bad.push(i as u32 + 1);
    }
    // Rows beyond the loop stay valid; row 10 (TAB position) is left as `row10`.
    let plan = run(&safe(), s).unwrap();
    let p = plan.preview();
    let listed: Vec<u32> = p.invalid_rows.iter().map(|r| r.row_no).collect();
    assert_eq!(listed, bad);
    assert!(
        p.invalid_rows
            .iter()
            .all(|r| r.issue.kind == IssueKind::Control)
    );
    assert!(
        p.invalid_rows
            .iter()
            .all(|r| r.issue.message.contains("(variable name)"))
    );
    assert_eq!(p.invalid as usize, bad.len());
    assert_eq!(p.ready as usize + bad.len(), 70);
}

#[test]
fn crlf_is_normalised_and_single_line_lf_refused_multiline_kept() {
    let doc = template(vars(), vec![text_el("n", "{{note}}")]);
    let mut s = spec(doc, 3);
    set(&mut s, 0, "note", json!("a\r\nb\rc"));
    set(&mut s, 1, "name", json!("x\r\ny"));
    set(&mut s, 2, "note", json!("tab\there"));
    let plan = run(&safe(), s).unwrap();
    let p = plan.preview();
    assert_eq!(p.invalid_rows.len(), 1);
    assert_eq!(p.invalid_rows[0].row_no, 2);
    let rec = plan.ready_records().next().unwrap().1;
    assert_eq!(rec["note"], "a\nb\nc");
    assert_eq!(p.sample[0].texts[0].text, "a\nb\nc");
    assert_eq!(p.sample[1].texts[0].text, "tab\there");
}

#[test]
fn printer_language_injection_strings_pass_untouched_and_are_not_unsafe_by_themselves() {
    let hostile = [
        "^XA^FO50,50^FDpwned^FS^XZ",
        "~JA^PQ9999",
        "\"; PRINT 1000; \"",
        "!0 200 200 210 1 PRINT",
        "{{name}}{{#if}}",
        "_5E_7E\\\"",
    ];
    let mut s = spec(hello(), hostile.len());
    for (i, h) in hostile.iter().enumerate() {
        set(&mut s, i, "name", json!(h));
    }
    let plan = run(&safe(), s).unwrap();
    // The 40 character limit of `name` may reject the longest; the rest keep their text.
    for sample in &plan.preview().sample {
        let i = sample.row_no as usize - 1;
        assert_eq!(sample.texts[0].text, format!("Hello, {}!", hostile[i]));
    }
    assert!(plan.preview().startable);
}

#[test]
fn unicode_tricks_are_flagged_by_class_not_rewritten() {
    let mut s = spec(hello(), 6);
    set(&mut s, 0, "name", json!("a\u{2028}b"));
    set(&mut s, 1, "name", json!("a\u{0085}b"));
    set(&mut s, 2, "name", json!("a\u{202e}b\u{200b}\u{feff}"));
    set(&mut s, 3, "name", json!("e\u{301}\u{1f600}"));
    set(&mut s, 4, "name", json!("\u{0}"));
    let plan = run(&safe(), s).unwrap();
    let bad: Vec<u32> = plan
        .preview()
        .invalid_rows
        .iter()
        .map(|r| r.row_no)
        .collect();
    // Line separator, NEL, bidi override and NUL are refused; the rest passes.
    assert_eq!(bad, [1, 2, 3, 5]);
    let t = &plan.preview().sample[0].texts[0].text;
    assert_eq!(t, "Hello, e\u{301}\u{1f600}!");
}

// ---- messages never echo cells -----------------------------------------------------

#[test]
fn messages_do_not_echo_cells() {
    let marker = "ZZ-SENSITIVE-ZZ";
    let mut s = spec(hello(), 6);
    set(&mut s, 0, "name", json!(format!("{marker}\u{0}")));
    set(&mut s, 1, "name", json!(format!("{marker}[wide]")));
    set(&mut s, 2, "name", json!(format!("{marker}[qr]")));
    set(&mut s, 3, "name", json!(marker.repeat(10))); // over the 40 character limit
    set(
        &mut s,
        4,
        "name",
        json!({"nested": [marker, {"k\u{1}": marker}]}),
    );
    let plan = run(
        &Host {
            safe: true,
            ..Host::default()
        },
        s,
    )
    .unwrap();
    let dump = all_messages(&plan);
    assert!(!dump.contains(marker), "{dump}");
    assert!(!dump.contains("SENSITIVE"), "{dump}");
    let kinds: Vec<IssueKind> = plan
        .preview()
        .invalid_rows
        .iter()
        .map(|r| r.issue.kind)
        .collect();
    assert!(kinds.contains(&IssueKind::Control));
    assert!(kinds.contains(&IssueKind::PrinterLimit));
    assert!(kinds.contains(&IssueKind::QrFit));
    assert!(kinds.contains(&IssueKind::Template));
    assert!(
        plan.preview()
            .invalid_rows
            .iter()
            .all(|r| r.issue.message.len() <= 256)
    );
}

#[test]
fn errors_of_failed_plans_do_not_echo_cells() {
    let marker = "ZZ-SENSITIVE-ZZ";
    let doc = template(vars(), vec![text_el("n", "{{unknown_var}}")]);
    let mut s = spec(doc, 2);
    set(&mut s, 0, "name", json!(marker));
    let e = run(&safe(), s).unwrap_err();
    assert!(matches!(e, BatchError::Template(_)));
    assert!(!format!("{e} {e:?}").contains(marker));
    let mut s = spec(hello(), 1);
    set(&mut s, 0, "name", json!(marker));
    s.copies = 0;
    let e = run(&safe(), s).unwrap_err();
    assert!(!format!("{e} {e:?}").contains(marker));
}

#[test]
fn secret_template_messages_are_fully_generic() {
    let doc = template(
        vars(),
        vec![text_el("pw", "wifi {{pw}}"), text_el("n", "{{name}}")],
    );
    let mut s = spec(doc, 3);
    s.records.contains_secrets = true;
    set(&mut s, 0, "pw", json!("hunter2"));
    set(&mut s, 1, "pw", json!("hunter3\u{0}"));
    set(&mut s, 2, "pw", json!("hunter4"));
    let plan = run(&safe(), s).unwrap();
    let p = plan.preview();
    assert_eq!(p.invalid_rows.len(), 1);
    assert!(!p.invalid_rows[0].issue.message.contains("variable"));
    let dump = format!("{p:?}{}", all_messages(&plan));
    assert!(!dump.contains("hunter"));
    // The text element that shows the secret is withheld, the other is not.
    let first = &p.sample[0];
    let pw = first.texts.iter().find(|t| t.element_id == "pw").unwrap();
    assert!(pw.masked && pw.text.is_empty());
    let n = first.texts.iter().find(|t| t.element_id == "n").unwrap();
    assert!(!n.masked && n.text == "row1");
    assert!(p.contains_secrets);
}

/// A row the data layer refused: its code and variable reach the plan, except when the
/// template holds secret variables (then no variable name is given).
#[test]
fn data_refused_rows_name_the_variable_unless_the_template_has_secrets() {
    use reyin_data::{Issue, RecordReport, RecordStatus, Severity};
    let refused = |doc: LabelDocument| {
        let mut s = spec(doc, 2);
        let mut rr = RecordReport::default();
        rr.row_no = 9;
        rr.status = RecordStatus::Error;
        let mut issue = Issue::default();
        issue.code = "E-LOCALE-REQUIRED".into();
        issue.severity = Severity::Error;
        issue.key = Some("name".into());
        rr.issues.push(issue);
        s.records.skipped.push(rr);
        run(&safe(), s).unwrap()
    };
    let plain = refused(hello_plain());
    let issue = &plain.preview().invalid_rows[0].issue;
    assert_eq!(issue.data_code.as_deref(), Some("E-LOCALE-REQUIRED"));
    assert_eq!(issue.variable.as_deref(), Some("name"));
    let secret = refused(hello());
    let issue = &secret.preview().invalid_rows[0].issue;
    assert_eq!(issue.data_code.as_deref(), Some("E-LOCALE-REQUIRED"));
    assert_eq!(issue.variable, None);
    assert!(!format!("{:?}", secret.preview().invalid_rows).contains("name"));
}

// ---- untrusted values, driver gate, raw elements, origin ---------------------------

/// A spec whose source looks like a read file (reader provenance).
fn from_file(mut s: BatchSpec) -> BatchSpec {
    s.records.source.sha256 = "ab".repeat(32);
    s.records.source.byte_len = 10;
    s
}

#[test]
fn file_batch_defaults_true() {
    assert!(spec(hello(), 1).untrusted_values);
    let plan = run(&safe(), from_file(spec(hello(), 1))).unwrap();
    assert!(plan.untrusted_values());
}

#[test]
fn in_memory_rows_with_every_flag_lowered_are_still_untrusted_without_a_proof() {
    // Rows from a webhook, a poll or the control API are built in memory; the caller
    // lowers both flags, but no proof exists, so the plan stays untrusted and blocked.
    let mut s = spec_with(hello(), records(3, true));
    s.untrusted_values = false;
    assert!(!s.records.untrusted_values);
    let host = Host::default();
    let plan = run(&host, s).unwrap();
    assert!(plan.untrusted_values());
    assert!(!plan.preview().startable);
    assert_eq!(
        plan.preview().blocking[0].slug,
        "driver_not_automation_safe"
    );
    // And a raw element is refused for it.
    let mut doc = hello();
    doc.elements.push(raw("r"));
    let mut s = spec_with(doc, records(3, true));
    s.untrusted_values = false;
    let plan = run(&safe(), s).unwrap();
    assert_eq!(
        plan.preview().blocking[0].slug,
        "raw_element_in_untrusted_batch"
    );
}

#[test]
fn only_an_editor_typed_proof_makes_values_trusted() {
    let origin = || PlanOrigin::editor_typed(EditorTypedProof::for_tests());
    let mut s = spec_with(hello(), records(1, true));
    s.untrusted_values = false;
    let plan = run_origin(&safe(), s, origin()).unwrap();
    assert!(!plan.untrusted_values());
    assert!(plan.preview().startable);
    // The proof does not override a caller who keeps the flag true.
    let s = spec_with(hello(), records(1, true));
    let plan = run_origin(&Host::default(), s, origin()).unwrap();
    assert!(plan.untrusted_values());
    // Typed rows have no data source: reader provenance with the proof is refused.
    let mut s = from_file(spec_with(hello(), records(1, true)));
    s.untrusted_values = false;
    assert!(matches!(
        run_origin(&Host::default(), s, origin()),
        Err(BatchError::InvalidSpec { field: "origin" })
    ));
}

#[test]
fn control_api_input_cannot_claim_local_user() {
    // No flag, field or default of the spec or the records can produce a local origin.
    let host = Host::default();
    let mut s = from_file(spec(hello(), 2));
    s.untrusted_values = false;
    let plan = run(&host, s).unwrap();
    assert!(!plan.preview().origin.is_local_file());
    assert!(!plan.preview().startable);
    assert!(plan.preview().notices.is_empty());
}

#[test]
fn flow_and_poll_cannot_claim_local_user() {
    // In-memory rows with a "local" looking source name are still unattended.
    let host = Host::default();
    let mut s = spec(hello(), 2);
    s.records.source.name = Some("local-file.csv".into());
    let plan = run(&host, s).unwrap();
    assert_eq!(plan.preview().origin, PlanOrigin::unattended().kind());
    assert!(!plan.preview().startable);
}

#[test]
fn a_local_file_origin_needs_a_real_file_source() {
    let origin = PlanOrigin::local_file(LocalFileProof::for_tests());
    assert!(matches!(
        run_origin(&Host::default(), spec(hello(), 1), origin),
        Err(BatchError::InvalidSpec { field: "origin" })
    ));
}

#[test]
fn unsafe_driver_refused_for_untrusted_values() {
    let host = Host::default(); // safe = false
    let plan = run(&host, spec(hello(), 5)).unwrap();
    let p = plan.preview();
    assert!(!p.startable);
    assert_eq!(p.blocking.len(), 1);
    assert_eq!(p.blocking[0].slug, "driver_not_automation_safe");
    assert_eq!(p.blocking[0].printer, Some(PrinterId("p".into())));
    assert_eq!(p.chunks, 0);
    assert!(plan.chunks().is_empty());
    assert_eq!(
        host.preflights.load(Ordering::SeqCst),
        0,
        "no row work when blocked"
    );
    // `start` is refused with E_UNSUPPORTED_OPTION before any chunk exists.
    let err = plan.ensure_startable().unwrap_err();
    assert_eq!(err.code(), ErrorCode::EUnsupportedOption);
}

#[test]
fn a_host_that_does_not_answer_is_not_automation_safe() {
    let plan = block_on(plan_batch(
        &SilentHost,
        &Engine::new(),
        spec(hello(), 2),
        &BatchConfig::default(),
        PlanOrigin::unattended(),
        &Budget::default(),
    ))
    .unwrap();
    assert!(!plan.preview().startable);
}

#[test]
fn a_failing_capability_query_fails_the_plan() {
    let host = Host {
        fail_automation_query: true,
        ..Host::default()
    };
    assert!(run(&host, spec(hello(), 2)).is_err());
}

#[test]
fn safe_driver_plans_normally() {
    let plan = run(&safe(), spec(hello(), 5)).unwrap();
    let p = plan.preview();
    assert!(p.startable && p.blocking.is_empty() && p.notices.is_empty());
    assert_eq!((p.selected, p.ready, p.invalid, p.chunks), (5, 5, 0, 1));
}

fn local() -> PlanOrigin {
    PlanOrigin::local_file(LocalFileProof::for_tests())
}

#[test]
fn local_file_user_started_escape_only_allowed_with_notice() {
    let host = Host::default();
    let plan = run_origin(&host, from_file(spec(hello(), 3)), local()).unwrap();
    let p = plan.preview();
    assert!(p.startable && p.blocking.is_empty());
    assert_eq!(p.notices.len(), 2);
    assert_eq!(p.notices[0].slug, "escape_only_driver");
    // It also says the chunks cannot print until the driver reports its label count.
    assert_eq!(p.notices[1].slug, "label_count_unproven");
    assert!(!p.notices[1].text.is_empty());
    assert!(p.notices[0].text.contains("no firmware coverage"));
    assert!(p.notices[0].text.contains("escape-only profile"));
    assert!(p.origin.is_local_file());
    // untrusted stays true for a user-started batch.
    assert!(plan.untrusted_values());
    // A safe driver needs no notice.
    let plan = run_origin(&safe(), from_file(spec(hello(), 3)), local()).unwrap();
    assert!(plan.preview().notices.is_empty());
}

#[test]
fn the_default_origin_is_unattended() {
    assert_eq!(PlanOrigin::default(), PlanOrigin::unattended());
    let plan = run(&Host::default(), from_file(spec(hello(), 1))).unwrap();
    assert!(!plan.preview().startable);
}

#[test]
fn raw_element_blocks_plan_even_for_local_file_and_safe_driver() {
    let mut doc = hello();
    doc.elements.push(Element::Group(GroupElement {
        common: common("g"),
        children: vec![Element::Group(GroupElement {
            common: common("g2"),
            children: vec![raw("r")],
        })],
    }));
    for origin in [PlanOrigin::unattended(), local()] {
        let host = safe();
        let plan = run_origin(&host, from_file(spec(doc.clone(), 3)), origin).unwrap();
        let p = plan.preview();
        assert!(!p.startable);
        assert_eq!(p.blocking[0].slug, "raw_element_in_untrusted_batch");
        assert_eq!(p.blocking[0].element.as_deref(), Some("1.0.0"));
        assert_eq!(
            plan.ensure_startable().unwrap_err().code(),
            ErrorCode::EUnsupportedOption
        );
        assert_eq!(host.preflights.load(Ordering::SeqCst), 0);
    }
    // A hidden raw element is refused too, and so is one with no variables.
    let mut doc = hello();
    let mut r = raw("hidden");
    if let Element::RawPassthrough(e) = &mut r {
        e.common.hidden = true;
    }
    doc.elements.push(r);
    let plan = run(&safe(), spec(doc, 1)).unwrap();
    assert!(!plan.preview().startable);
}

#[test]
fn trusted_typed_batch_with_a_raw_element_is_blocked() {
    let mut doc = hello();
    doc.elements.push(raw("r"));
    let mut s = spec_with(doc, records(1, true));
    s.untrusted_values = false;
    let host = safe();
    let plan = run_origin(
        &host,
        s,
        PlanOrigin::editor_typed(EditorTypedProof::for_tests()),
    )
    .unwrap();
    let p = plan.preview();
    assert!(!p.untrusted_values);
    assert!(!p.startable);
    assert_eq!(p.blocking[0].slug, "raw_element_in_untrusted_batch");
    assert_eq!(host.preflights.load(Ordering::SeqCst), 0);
}

#[test]
fn trusted_typed_batch_on_an_unsafe_driver_is_blocked() {
    let mut s = spec_with(hello(), records(1, true));
    s.untrusted_values = false;
    let plan = run_origin(
        &Host::default(),
        s,
        PlanOrigin::editor_typed(EditorTypedProof::for_tests()),
    )
    .unwrap();
    let p = plan.preview();
    assert!(!p.startable);
    assert_eq!(p.blocking[0].slug, "driver_not_automation_safe");
}

#[test]
fn trusted_typed_batch_without_raw_elements_on_a_safe_driver_starts() {
    let mut s = spec_with(hello(), records(1, true));
    s.untrusted_values = false;
    let plan = run_origin(
        &safe(),
        s,
        PlanOrigin::editor_typed(EditorTypedProof::for_tests()),
    )
    .unwrap();
    assert!(plan.preview().startable);
    assert!(!plan.preview().untrusted_values);
}

// ---- physical labels, windows, limits ----------------------------------------------

#[test]
fn physical_labels_count_ready_rows_times_copies() {
    let mut s = spec(hello(), 10);
    set(&mut s, 3, "name", json!("bad\u{0}"));
    s.copies = 4;
    let plan = run(&safe(), s).unwrap();
    let p = plan.preview();
    assert_eq!((p.ready, p.invalid), (9, 1));
    assert_eq!(p.physical_labels, 36);
    assert_eq!(p.physical_labels, 36);
    assert_eq!(p.chunks as usize, plan.chunks().len());
}

#[test]
fn limits_are_checked_before_any_row_work() {
    let host = safe();
    // 1,001 rows x 1,000 copies is 1,001,000 labels.
    let mut s = spec(hello(), 1001);
    s.copies = 1000;
    match run(&host, s) {
        Err(BatchError::TooLarge {
            what: "physical_labels",
            ..
        }) => {}
        other => panic!("{other:?}"),
    }
    // One 5 MiB cell is refused as a single record, nothing is resolved.
    let mut s = spec(hello(), 2);
    set(&mut s, 0, "name", json!("x".repeat(5 * 1024 * 1024)));
    match run(&host, s) {
        Err(BatchError::TooLarge { what: "record", .. }) => {}
        other => panic!("{other:?}"),
    }
    // Many large records exceed the 64 MiB the batch may hold.
    let mut s = spec(hello(), 20);
    for i in 0..20 {
        set(
            &mut s,
            i,
            "name",
            json!("y".repeat(3 * 1024 * 1024 + 512 * 1024)),
        );
    }
    match run(&host, s) {
        Err(BatchError::TooLarge {
            what: "records", ..
        }) => {}
        other => panic!("{other:?}"),
    }
    assert_eq!(host.preflights.load(Ordering::SeqCst), 0);
}

#[test]
fn hostile_shapes_make_the_row_invalid_without_recursion() {
    let mut deep = json!("leaf");
    for _ in 0..200 {
        deep = json!([deep]);
    }
    let mut s = spec(hello(), 3);
    set(&mut s, 0, "name", deep);
    set(
        &mut s,
        1,
        "name",
        Value::Array((0..70_000).map(|_| json!(1)).collect()),
    );
    let plan = run(&safe(), s).unwrap();
    let p = plan.preview();
    assert_eq!(p.invalid_rows.len(), 2);
    assert!(
        p.invalid_rows
            .iter()
            .all(|r| r.issue.code == ErrorCode::EDocumentTooLarge)
    );
    assert_eq!(p.ready, 1);
}

#[test]
fn invalid_rows_are_capped_but_counted() {
    let mut s = spec(hello(), 1_500);
    for i in 0..1_500 {
        set(&mut s, i, "name", json!("a\u{0}"));
    }
    set(&mut s, 1_499, "name", json!("fine"));
    let plan = run(&safe(), s).unwrap();
    let p = plan.preview();
    assert_eq!(p.invalid, 1_499);
    assert_eq!(p.invalid_rows.len(), 1_000);
    assert_eq!(p.invalid_rows[0].row_no, 1);
}

#[test]
fn hundred_thousand_rows_resolve_in_windows() {
    let host = safe();
    let plan = run(&host, spec(hello(), 100_000)).unwrap();
    let p = plan.preview();
    assert_eq!(p.ready, 100_000);
    assert_eq!(p.sample.len(), 20);
    assert_eq!(p.chunks, 200);
    // Never more than 1,000 labels at once: exactly 100 windows of 1,000 rows.
    assert_eq!(host.max_window_labels.load(Ordering::SeqCst), 1_000);
    assert_eq!(host.windows.load(Ordering::SeqCst), 100);
}

#[test]
fn window_size_is_bounded_in_labels_for_every_copies_value() {
    for copies in [1u32, 3, 7, 250, 1000] {
        let host = safe();
        let mut s = spec(hello(), 1_200 / copies.min(1_200) as usize + 5);
        s.copies = copies;
        run(&host, s).unwrap();
        let max = host.max_window_labels.load(Ordering::SeqCst);
        assert!(
            max <= 1_000 && max >= copies as usize,
            "copies {copies}: {max}"
        );
        if copies > 1 {
            assert!(host.windows.load(Ordering::SeqCst) > 1, "copies {copies}");
        }
    }
}

// ---- quantities and physical labels -------------------------------------------------

#[test]
fn physical_labels_include_quantity_column() {
    let mut s = spec(hello(), 4);
    let mut q = RowQuantities::new(10).unwrap();
    q.set(1, 5).unwrap();
    q.set(3, 2).unwrap();
    s.quantities = Some(q);
    s.copies = 1; // rows without a quantity print one label
    let plan = run(&safe(), s).unwrap();
    let p = plan.preview();
    assert_eq!(p.physical_labels, 5 + 1 + 2 + 1);
    let labels: u32 = plan.chunks().iter().map(|c| c.labels).sum();
    assert_eq!(u64::from(labels), p.physical_labels);
    assert_eq!(plan.chunks()[0].row_copies, [5, 1, 2, 1]);
}

#[test]
fn quantity_over_ceiling_row_error() {
    let mut s = spec(hello(), 6);
    let mut q = RowQuantities::new(10).unwrap();
    q.set(1, 11).unwrap(); // just over
    q.set(2, u64::MAX).unwrap(); // absurd, never wrapped
    q.set(3, 0).unwrap(); // nothing to print
    q.set(4, 10).unwrap(); // at the ceiling is fine
    s.quantities = Some(q);
    let plan = run(&safe(), s).unwrap();
    let p = plan.preview();
    let kinds: Vec<(u32, IssueKind)> = p
        .invalid_rows
        .iter()
        .map(|r| (r.row_no, r.issue.kind))
        .collect();
    assert_eq!(
        kinds,
        [
            (1, IssueKind::QuantityOverCeiling),
            (2, IssueKind::QuantityOverCeiling),
            (3, IssueKind::Data)
        ]
    );
    assert!(
        p.invalid_rows[0]
            .issue
            .message
            .contains("quantity_over_ceiling")
    );
    // Never clamped: the over-ceiling rows are absent, the rest keep their quantity.
    assert_eq!(p.physical_labels, 10 + 1 + 1);
    assert_eq!(p.invalid, 3);
}

#[test]
fn physical_labels_total_is_capped_before_any_row_work() {
    let host = safe();
    let mut s = spec(hello(), 1_001);
    let mut q = RowQuantities::new(1_000).unwrap();
    for n in 1..=1_001 {
        q.set(n, 1_000).unwrap();
    }
    s.quantities = Some(q);
    match run(&host, s) {
        Err(BatchError::TooLarge {
            what: "physical_labels",
            limit,
        }) => {
            assert_eq!(limit, 1_000_000)
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(host.preflights.load(Ordering::SeqCst), 0);
    assert!(RowQuantities::new(0).is_err() && RowQuantities::new(1_001).is_err());
    assert!(RowQuantities::new(5).unwrap().set(0, 1).is_err());
}

// ---- counters follow only what core prints -------------------------------------------

#[test]
fn rows_dropped_by_preflight_or_template_do_not_consume_counters() {
    for copies in [1u32, 3] {
        let doc = dated_counter_template();
        let now = datetime!(2024-06-01 12:00:00 UTC);
        let mut s = spec(doc.clone(), 7);
        set(&mut s, 1, "name", json!("x[wide]")); // fails preflight after resolving
        set(&mut s, 3, "name", json!("y".repeat(60))); // fails in the template (over max_len)
        set(&mut s, 4, "name", json!("z[qr]"));
        s.copies = copies;
        s.render_time = Some(now);
        let valid: Vec<_> = s
            .records
            .records
            .iter()
            .enumerate()
            .filter(|(i, _)| ![1, 3, 4].contains(i))
            .map(|(_, r)| r.clone())
            .collect();
        let host = Host {
            safe: true,
            counters: BTreeMap::from([("serial".to_string(), 100)]),
            ..Host::default()
        };
        let plan = run(&host, s).unwrap();
        let printed = printed_first_copies(&doc, &valid, copies, now, host.counters.clone(), true);
        let p = plan.preview();
        assert_eq!(p.ready as usize, valid.len());
        for (sample, want) in p.sample.iter().zip(&printed) {
            let got: BTreeMap<_, _> = sample
                .texts
                .iter()
                .map(|t| (t.element_id.clone(), t.text.clone()))
                .collect();
            assert_eq!(&got, want, "copies {copies}");
        }
        assert_eq!(
            p.counters[0].next_after,
            100 + 3 * valid.len() as i64 * i64::from(copies)
        );
    }
}

#[test]
fn a_preflight_error_that_is_not_about_the_row_fails_the_plan() {
    let mut s = spec(hello(), 4);
    set(&mut s, 2, "name", json!("p[gone]"));
    match run(&safe(), s) {
        Err(BatchError::Core(e)) => assert_eq!(e.code, ErrorCode::EPrinterNotFound),
        other => panic!("{other:?}"),
    }
}

#[test]
fn range_selection_applies_before_validation() {
    let mut s = spec(hello(), 10);
    set(&mut s, 0, "name", json!("bad\u{0}"));
    s.range = Some(RowRange::new(2, Some(5)));
    let plan = run(&safe(), s).unwrap();
    assert_eq!(plan.preview().selected, 4);
    assert_eq!(plan.preview().invalid, 0);
}

#[test]
fn header_zero_ready_and_cancel() {
    let mut s = spec(hello(), 2);
    s.records.header_decision.needs_confirmation = true;
    assert!(matches!(
        run(&safe(), s),
        Err(BatchError::InvalidSpec { field: "header" })
    ));
    let mut s = spec(hello(), 2);
    set(&mut s, 0, "name", json!("a\u{0}"));
    set(&mut s, 1, "name", json!("b\u{0}"));
    // Every row refused: a plan that names the rows, not an error with a field name.
    let plan = run(&safe(), s).unwrap();
    let p = plan.preview();
    assert_eq!((p.ready, p.invalid, p.chunks), (0, 2, 0));
    assert!(!p.startable);
    assert_eq!(
        p.invalid_rows.iter().map(|r| r.row_no).collect::<Vec<_>>(),
        vec![1, 2]
    );
    assert!(plan.chunks().is_empty());
    // Such a plan can never be started.
    assert_eq!(
        plan.ensure_startable().unwrap_err().code(),
        ErrorCode::EUnsupportedOption
    );
    let token = CancelToken::new();
    token.cancel();
    let mut b = Budget::default();
    b.cancel = Some(token);
    let r = block_on(plan_batch(
        &safe(),
        &Engine::new(),
        spec(hello(), 2),
        &BatchConfig::default(),
        PlanOrigin::unattended(),
        &b,
    ));
    assert!(r.is_err());
}

#[test]
fn a_plan_has_no_side_effects_on_the_host() {
    let host = safe();
    run(&host, spec(hello(), 3)).unwrap();
    assert_eq!(host.preflights.load(Ordering::SeqCst), 3);
    assert!(host.counters.is_empty());
}

// ---- pinned time, counters, preview equals printed text ----------------------------

fn dated_counter_template() -> LabelDocument {
    let mut doc = template(vars(), vec![text_el("greeting", "Hello, {{name}}!")]);
    let date: Element = serde_json::from_value(json!({
        "type": "date", "id": "when", "frame": frame(), "format": "yyyy-MM-dd HH:mm"
    }))
    .unwrap();
    let counter: Element = serde_json::from_value(json!({
        "type": "counter", "id": "seq", "frame": frame(), "name": "serial",
        "start": 1, "step": 3, "pad": 4, "prefix": "SEQ-"
    }))
    .unwrap();
    doc.elements.push(date);
    doc.elements.push(counter);
    doc
}

/// What core prints: every record and copy resolved in turn against the shared local
/// zone with the job's pinned time, counters continuing from the journal.
fn printed_first_copies(
    doc: &LabelDocument,
    recs: &[serde_json::Map<String, Value>],
    copies: u32,
    now: time::OffsetDateTime,
    start: BTreeMap<String, i64>,
    untrusted: bool,
) -> Vec<BTreeMap<String, String>> {
    let engine = Engine::new();
    let mut counters = start;
    let mut ctx = RenderContext::fixed();
    ctx.now = now;
    ctx.timezone = reyin_templates::local_timezone();
    ctx.untrusted_values = untrusted;
    let mut out = Vec::new();
    for rec in recs {
        for copy in 0..copies {
            ctx.counters = CounterSource::Local(counters.clone());
            let o = engine
                .resolve(doc, std::slice::from_ref(rec), &mut ctx)
                .unwrap();
            counters.extend(o.counters_next);
            if copy == 0 {
                let label = &o.labels[0].document;
                out.push(
                    label
                        .elements
                        .iter()
                        .filter_map(|e| match e {
                            Element::Text(t) => Some((t.common.id.clone(), t.text.clone())),
                            _ => None,
                        })
                        .collect(),
                );
            }
        }
    }
    out
}

/// The `yyyy-MM-dd HH:mm` local text `at` resolves to, in the zone the plan uses.
fn local_text(at: time::OffsetDateTime) -> String {
    let zone = reyin_templates::local_timezone();
    let local = at.to_offset(zone.get_offset_utc(&at).to_utc());
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        local.year(),
        u8::from(local.month()),
        local.day(),
        local.hour(),
        local.minute()
    )
}

/// An instant at 23:30 or 00:30 local, chosen where the local and UTC dates differ.
fn near_local_midnight() -> time::OffsetDateTime {
    let zone = reyin_templates::local_timezone();
    for target in [
        datetime!(2024-12-31 23:30:00 UTC),
        datetime!(2024-12-31 00:30:00 UTC),
    ] {
        let offset = zone.get_offset_utc(&target).to_utc();
        let instant = target - time::Duration::seconds(i64::from(offset.whole_seconds()));
        if instant.to_offset(offset).date() != instant.date() {
            return instant;
        }
    }
    // A UTC host has no such instant; the pinned time is still near midnight.
    datetime!(2024-12-31 23:59:58 UTC)
}

#[test]
fn preview_equals_printed_text() {
    for copies in [1u32, 3] {
        let doc = dated_counter_template();
        let now = near_local_midnight();
        let mut s = spec(doc.clone(), 6);
        set(&mut s, 2, "name", json!("bad\u{0}")); // invalid rows take no counter value
        s.copies = copies;
        s.render_time = Some(now);
        let host = Host {
            safe: true,
            counters: BTreeMap::from([("serial".to_string(), 10)]),
            ..Host::default()
        };
        let valid: Vec<_> = s
            .records
            .records
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != 2)
            .map(|(_, r)| r.clone())
            .collect();
        let plan = run(&host, s).unwrap();
        let printed = printed_first_copies(&doc, &valid, copies, now, host.counters.clone(), true);
        let p = plan.preview();
        assert_eq!(p.render_time, now);
        assert_eq!(p.sample.len(), printed.len());
        for (sample, want) in p.sample.iter().zip(&printed) {
            let got: BTreeMap<_, _> = sample
                .texts
                .iter()
                .map(|t| (t.element_id.clone(), t.text.clone()))
                .collect();
            assert_eq!(&got, want, "copies {copies}");
        }
        // The date is the pinned time in the same zone core prints with, not UTC and not "now".
        let date_text = &p.sample[0]
            .texts
            .iter()
            .find(|t| t.element_id == "when")
            .unwrap()
            .text;
        assert_eq!(date_text, &local_text(now));
        if now
            .to_offset(
                reyin_templates::local_timezone()
                    .get_offset_utc(&now)
                    .to_utc(),
            )
            .date()
            != now.date()
        {
            let utc_text = format!(
                "{:04}-{:02}-{:02} {:02}:{:02}",
                now.year(),
                u8::from(now.month()),
                now.day(),
                now.hour(),
                now.minute()
            );
            assert_ne!(date_text, &utc_text, "the preview must not use UTC's date");
        }
        // Counters: the journal's next value and the projection after the batch.
        let c = &p.counters[0];
        assert_eq!(
            (c.name.as_str(), c.first, c.illustrative),
            ("serial", Some(10), true)
        );
        assert_eq!(c.next_after, 10 + 3 * 5 * i64::from(copies));
    }
}

#[test]
fn counter_preview_without_journal_state_starts_from_the_template() {
    let doc = dated_counter_template();
    let plan = run(&safe(), spec(doc, 2)).unwrap();
    let c = &plan.preview().counters[0];
    assert_eq!(c.first, None);
    assert_eq!(c.next_after, 1 + 3 * 2);
    assert_eq!(
        plan.preview().sample[0]
            .texts
            .iter()
            .find(|t| t.element_id == "seq")
            .unwrap()
            .text,
        "SEQ-0001"
    );
}

#[test]
fn sample_text_is_capped() {
    let doc = template(
        json!([{"key": "note", "kind": {"type": "multiline"}, "label": "n"}]),
        vec![text_el("n", "{{note}}")],
    );
    let mut s = spec(doc, 1);
    set(&mut s, 0, "note", json!("z".repeat(2_000)));
    let plan = run(&safe(), s).unwrap();
    let t = &plan.preview().sample[0].texts[0];
    assert!(t.truncated);
    assert_eq!(t.text.chars().count(), 512);
}

#[test]
fn sample_rows_follow_preview_rows() {
    let host = safe();
    let plan = block_on(plan_batch(
        &host,
        &Engine::new(),
        spec(hello(), 50),
        &BatchConfig::default(),
        PlanOrigin::unattended(),
        &Budget::default(),
    ))
    .unwrap();
    assert_eq!(plan.preview().sample.len(), 20);
}

#[test]
fn a_structural_template_error_fails_the_plan_with_no_row_work() {
    let doc = template(vars(), vec![text_el("n", "{{no_such_variable}}")]);
    let host = safe();
    let e = run(&host, spec(doc, 3)).unwrap_err();
    assert!(matches!(e, BatchError::Template(_)));
    assert_eq!(host.preflights.load(Ordering::SeqCst), 0);
}

#[cfg(feature = "test-util")]
#[test]
fn allow_mode_keeps_rows_but_still_normalises_line_ends() {
    use reyin_batch::ControlCharPolicy;
    let mut s = spec(hello(), 2);
    set(&mut s, 0, "name", json!("a\u{1}b"));
    set(&mut s, 1, "name", json!("c\r\nd"));
    let cfg = BatchConfig::default().with_control_chars(ControlCharPolicy::Allow);
    let plan = block_on(plan_batch(
        &safe(),
        &Engine::new(),
        s,
        &cfg,
        PlanOrigin::unattended(),
        &Budget::default(),
    ))
    .unwrap();
    assert_eq!(plan.preview().ready, 2);
    assert_eq!(plan.ready_records().nth(1).unwrap().1["name"], "c\nd");
}
