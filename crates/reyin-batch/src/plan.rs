//! Planning: pre-validate every selected row, build the preview, and decide whether the
//! batch may start. A plan has no side effects: it writes no journal row, allocates no
//! counter and sends nothing to a printer.
//!
//! Order of work, with every limit checked on counts before anything is allocated:
//!
//! 1. scalar and header checks, row selection, label and row limits;
//! 2. the template, the batch-level gates (raw printer-command elements, the driver
//!    gate) and, if one blocks, an early return with the totals and no row work;
//! 3. a shape scan of every record (depth, node count, size) without recursion;
//! 4. the control-character policy;
//! 5. resolution in windows of at most 1,000 labels against the shared context
//!    (process-local zone, locale `en`, the one pinned render time), the same context
//!    core uses, then a per-row preflight against the printer;
//! 6. the chunk plan of the rows that survived.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use reyin_data::{Budget, Record};
use reyin_model::ErrorCode;
use reyin_model::ids::PrinterId;
use reyin_model::label::{Element, LabelDocument, VariableKind};
use reyin_model::options::PrintOptions;
use reyin_templates::{CounterSource, Engine, RenderContext, ResolvedLabel};
use time::OffsetDateTime;

use crate::host::{OriginKind, PlanHost, PlanOrigin};
use crate::issue::{
    BlockingIssue, ESCAPE_ONLY_TEXT, InvalidRow, IssueKind, LABEL_COUNT_UNPROVEN_TEXT,
    MAX_MESSAGE_BYTES, Notice, RowIssue,
};
use crate::limits::{
    MAX_CHUNK_RECORD_BYTES, MAX_LABELS, MAX_LABELS_PER_CHUNK, MAX_RECORD_BYTES, MAX_ROWS,
};
use crate::planner::{Chunk, PlannedRow, plan_chunks, record_bytes, rows_per_chunk};
use crate::policy::{self, Fault, KeyKinds};
use crate::{BatchConfig, BatchError, BatchSpec, TemplateRef};

/// Invalid rows listed in a preview (the true count is always returned).
pub const MAX_LISTED_INVALID: usize = 1_000;
/// Most rows in the text sample of a preview.
pub const MAX_SAMPLE_ROWS: usize = 200;
/// Most text elements shown per sample row.
pub const MAX_SAMPLE_TEXTS: usize = 64;
/// Most characters of one sample text.
pub const MAX_SAMPLE_CHARS: usize = 512;

/// Slug: the driver has not passed the hostile-value set and the batch is not user-started.
pub const SLUG_DRIVER_NOT_AUTOMATION_SAFE: &str = "driver_not_automation_safe";
/// Slug: the template holds a raw printer-command element (refused for every batch, whatever its origin).
pub const SLUG_RAW_ELEMENT_IN_UNTRUSTED_BATCH: &str = "raw_element_in_untrusted_batch";
/// Slug of the non-blocking notice for a user-started batch on an unvetted driver.
pub const SLUG_ESCAPE_ONLY_DRIVER: &str = "escape_only_driver";
/// Stable slug of the notice that a user-started batch on a driver that has not passed the
/// corpus cannot print yet: the driver does not report its own label count, and the chunk
/// re-check (BAT-75) refuses to send without it.
pub const SLUG_LABEL_COUNT_UNPROVEN: &str = "label_count_unproven";

/// One text element of a resolved sample row.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SampleText {
    /// The template element's id.
    pub element_id: String,
    /// The resolved text; empty when `masked`.
    pub text: String,
    /// The text was cut at 512 characters.
    pub truncated: bool,
    /// The element shows a Secret variable and its text is withheld.
    pub masked: bool,
}

/// The resolved text of one row (text only; no rendering).
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SamplePreview {
    /// The row's number.
    pub row_no: u32,
    /// Its text elements, in document order.
    pub texts: Vec<SampleText>,
}

// Values may be personal data: debug output shows counts only.
impl fmt::Debug for SampleText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SampleText")
            .field("element_id", &self.element_id)
            .field(
                "text",
                &format_args!("({} bytes, redacted)", self.text.len()),
            )
            .field("masked", &self.masked)
            .field("truncated", &self.truncated)
            .finish()
    }
}

impl fmt::Debug for SamplePreview {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SamplePreview")
            .field("row_no", &self.row_no)
            .field("texts", &self.texts)
            .finish()
    }
}

/// The journaled and projected state of one counter.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CounterPreview {
    /// The counter's name.
    pub name: String,
    /// The next value in the journal now; `None` when the template never printed it.
    pub first: Option<i64>,
    /// The next value after this batch, if nothing else prints the template meanwhile.
    pub next_after: i64,
    /// Always true: core allocates counters when each chunk is submitted, so the values
    /// printed can differ from these when anything else prints the same template.
    pub illustrative: bool,
}

/// The limits a plan applied.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct AppliedLimits {
    /// Copies of every row.
    pub copies: u32,
    /// Rows per chunk after the label cap.
    pub rows_per_chunk: u32,
    /// Labels in one core job.
    pub labels_per_chunk: u32,
    /// Rows in one batch.
    pub max_rows: u32,
    /// Physical labels in one batch.
    pub max_labels: u64,
    /// Serialized bytes of records in one chunk.
    pub max_chunk_record_bytes: usize,
}

/// What a plan found. Totals first; the sample is resolved text only.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Preview {
    /// Rows of the batch (valid and invalid, in range).
    pub selected: u32,
    /// Valid rows.
    pub ready: u32,
    /// Invalid rows (the true total; `invalid_rows` is capped).
    pub invalid: u32,
    /// Physical labels: the sum over ready rows of each row's copies (its quantity when
    /// a quantity is mapped). Caps and audit records compare against this count.
    pub physical_labels: u64,
    /// Core jobs.
    pub chunks: u32,
    /// The first rows' resolved text, Secret values withheld.
    pub sample: Vec<SamplePreview>,
    /// Up to 1,000 invalid rows, by row number.
    pub invalid_rows: Vec<InvalidRow>,
    /// Counter projections.
    pub counters: Vec<CounterPreview>,
    /// A Secret value is bound: the batch cannot survive a restart.
    pub contains_secrets: bool,
    /// The one pinned render time.
    pub render_time: OffsetDateTime,
    /// The limits applied.
    pub limits: AppliedLimits,
    /// The values are untrusted (every chunk is submitted with the flag set).
    pub untrusted_values: bool,
    /// Where the start comes from.
    pub origin: OriginKind,
    /// Findings that stop the batch.
    pub blocking: Vec<BlockingIssue>,
    /// Findings that do not.
    pub notices: Vec<Notice>,
    /// No blocking finding.
    pub startable: bool,
}

/// A validated plan. Holds the normalised records of the ready rows in memory
/// (at most 64 MiB); its debug output shows counts only.
pub struct BatchPlan {
    preview: Preview,
    template: LabelDocument,
    rows: Vec<(u32, Record)>,
    chunks: Vec<Chunk>,
    meta: PlanMeta,
}

/// What `start` persists besides the rows: the scalar inputs of the spec, kept so a plan
/// can be stored without the spec. No cell value is in here.
#[derive(Clone, Debug)]
pub(crate) struct PlanMeta {
    pub(crate) printer: PrinterId,
    pub(crate) options: PrintOptions,
    pub(crate) title: String,
    pub(crate) reprint_safe: bool,
    pub(crate) idempotency_key: Option<String>,
    pub(crate) copies: u32,
    pub(crate) chunk_size: u32,
    pub(crate) source_sha256: Option<String>,
    pub(crate) mapping_sha256: Option<String>,
    pub(crate) digest: String,
}

impl fmt::Debug for BatchPlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BatchPlan")
            .field("ready", &self.rows.len())
            .field("chunks", &self.chunks.len())
            .field("startable", &self.preview.startable)
            .finish_non_exhaustive()
    }
}

impl Drop for BatchPlan {
    /// A plan with secrets overwrites the record values it holds (best effort, see `wipe`).
    fn drop(&mut self) {
        if self.preview.contains_secrets {
            for (_, record) in &mut self.rows {
                crate::wipe::wipe_record(record);
            }
        }
    }
}

impl BatchPlan {
    /// Set the idempotency key a start of this plan uses. The key is not part of the plan
    /// digest, so a service that learns the key only at start (the control API) sets it here.
    pub fn set_idempotency_key(&mut self, key: Option<String>) {
        self.meta.idempotency_key = key;
    }

    /// The preview.
    pub fn preview(&self) -> &Preview {
        &self.preview
    }

    /// A Secret value is bound.
    pub fn contains_secrets(&self) -> bool {
        self.preview.contains_secrets
    }

    /// Whether every chunk is submitted with `untrusted_values` set.
    pub fn untrusted_values(&self) -> bool {
        self.preview.untrusted_values
    }

    /// The pinned render time every chunk uses.
    pub fn render_time(&self) -> OffsetDateTime {
        self.preview.render_time
    }

    /// The template the rows were resolved against.
    pub fn template(&self) -> &LabelDocument {
        &self.template
    }

    /// The planned chunks, in input order.
    pub fn chunks(&self) -> &[Chunk] {
        &self.chunks
    }

    /// The same plan aimed at another printer. A stand-in for a plan made earlier and sent
    /// elsewhere, so tests can reach the chunk path with a printer the plan never checked.
    /// Exists only with the `test-util` feature.
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn with_printer_for_tests(mut self, printer: PrinterId) -> Self {
        self.meta.printer = printer;
        self
    }

    /// The printer the batch prints on.
    pub fn printer(&self) -> &PrinterId {
        &self.meta.printer
    }

    /// The job options of every chunk.
    pub fn options(&self) -> &PrintOptions {
        &self.meta.options
    }

    /// The title shown in lists (never derived from a value).
    pub fn title(&self) -> &str {
        &self.meta.title
    }

    /// The caller accepts a reprint after an interruption.
    pub fn reprint_safe(&self) -> bool {
        self.meta.reprint_safe
    }

    /// The idempotency key of the spec, if it set one (BAT-57).
    pub fn idempotency_key(&self) -> Option<&str> {
        self.meta.idempotency_key.as_deref()
    }

    /// Copies of every row unless a row has its own (`chunks()` lists them per row).
    pub fn copies(&self) -> u32 {
        self.meta.copies
    }

    /// Rows per chunk the spec asked for.
    pub fn chunk_size(&self) -> u32 {
        self.meta.chunk_size
    }

    /// SHA-256 of the source file, when the records came from one.
    pub fn source_sha256(&self) -> Option<&str> {
        self.meta.source_sha256.as_deref()
    }

    /// SHA-256 of the column mapping.
    pub fn mapping_sha256(&self) -> Option<&str> {
        self.meta.mapping_sha256.as_deref()
    }

    /// A hash of the plan inputs (BAT-57): the template, printer, options, copies, chunk
    /// size, the render time when the caller pinned one (not the "now" taken otherwise, so a
    /// retry planned a moment later is the same plan), the origin, whether secrets are present, title, `reprint_safe` and every ready row with its copies and
    /// record. Two plans with the same digest print the same labels. The values of Secret
    /// variables are left out, so the digest of a batch with secrets cannot be used to
    /// test a guess of a secret.
    pub fn digest(&self) -> &str {
        &self.meta.digest
    }

    /// The ready rows with their normalised records, in input order.
    pub fn ready_records(&self) -> impl Iterator<Item = (u32, &Record)> {
        self.rows.iter().map(|(n, r)| (*n, r))
    }

    /// Refuse a plan that has a blocking finding, is not startable or has no ready row.
    /// A start calls this before it creates any chunk.
    ///
    /// # Errors
    /// `E_UNSUPPORTED_OPTION` naming the finding's slug, or saying that no row can print.
    pub fn ensure_startable(&self) -> Result<(), BatchError> {
        match self.preview.blocking.first() {
            None if self.preview.ready == 0 || !self.preview.startable => {
                Err(BatchError::Core(reyin_model::Error::new(
                    ErrorCode::EUnsupportedOption,
                    "the batch cannot start: no row can be printed",
                )))
            }
            None => Ok(()),
            Some(b) => Err(BatchError::Core(reyin_model::Error::new(
                ErrorCode::EUnsupportedOption,
                format!("the batch cannot start: {}", b.slug),
            ))),
        }
    }
}

/// The index path of the first raw printer-command element, groups included.
pub(crate) fn raw_element_path(elements: &[Element]) -> Option<String> {
    for (i, el) in elements.iter().enumerate() {
        match el {
            Element::RawPassthrough(_) => return Some(i.to_string()),
            Element::Group(g) => {
                if let Some(p) = raw_element_path(&g.children) {
                    return Some(format!("{i}.{p}"));
                }
            }
            _ => {}
        }
    }
    None
}

pub(crate) fn has_counter(doc: &LabelDocument) -> bool {
    fn walk(els: &[Element]) -> bool {
        els.iter().any(|e| match e {
            Element::Counter(_) => true,
            Element::Group(g) => walk(&g.children),
            _ => false,
        })
    }
    walk(&doc.elements)
        || doc
            .variables
            .iter()
            .any(|v| matches!(v.kind, VariableKind::Counter { .. }))
}

/// Walk text elements in document order without recursion.
pub(crate) fn text_elements(elements: &[Element]) -> Vec<(&str, &str, bool)> {
    let mut out = Vec::new();
    let mut stack = vec![elements.iter()];
    while let Some(top) = stack.last_mut() {
        match top.next() {
            None => {
                stack.pop();
            }
            Some(Element::Text(t)) => {
                out.push((t.common.id.as_str(), t.text.as_str(), t.common.hidden))
            }
            Some(Element::Group(g)) => stack.push(g.children.iter()),
            Some(_) => {}
        }
    }
    out
}

/// Ids of template text elements that mention a Secret variable.
pub(crate) fn masked_ids(doc: &LabelDocument, secret_keys: &[String]) -> BTreeSet<String> {
    if secret_keys.is_empty() {
        return BTreeSet::new();
    }
    text_elements(&doc.elements)
        .into_iter()
        .filter(|(_, text, _)| secret_keys.iter().any(|k| text.contains(k.as_str())))
        .map(|(id, _, _)| id.to_owned())
        .collect()
}

fn sample_of(label: &LabelDocument, row_no: u32, masked: &BTreeSet<String>) -> SamplePreview {
    let texts = text_elements(&label.elements)
        .into_iter()
        .filter(|(_, _, hidden)| !hidden)
        .take(MAX_SAMPLE_TEXTS)
        .map(|(id, text, _)| {
            if masked.contains(id) {
                return SampleText {
                    element_id: id.to_owned(),
                    text: String::new(),
                    truncated: false,
                    masked: true,
                };
            }
            let truncated = text.chars().count() > MAX_SAMPLE_CHARS;
            SampleText {
                element_id: id.to_owned(),
                text: text.chars().take(MAX_SAMPLE_CHARS).collect(),
                truncated,
                masked: false,
            }
        })
        .collect();
    SamplePreview { row_no, texts }
}

fn push_invalid(
    rows: &mut Vec<InvalidRow>,
    line_of: &BTreeMap<u64, u64>,
    generic: bool,
    row_no: u32,
    kind: IssueKind,
    code: ErrorCode,
    key: Option<&str>,
) {
    rows.push(InvalidRow {
        row_no,
        source_line: line_of.get(&u64::from(row_no)).copied(),
        issue: RowIssue::new(kind, code, key, generic),
    });
}

pub(crate) fn structural(e: &impl fmt::Display) -> BatchError {
    let mut m = e.to_string();
    // Structural errors name the template, never a cell value; still bounded.
    let mut end = m.len().min(MAX_MESSAGE_BYTES);
    while !m.is_char_boundary(end) {
        end -= 1;
    }
    m.truncate(end);
    BatchError::Template(m)
}

/// A row on its way through resolution.
struct Cand {
    row_no: u32,
    copies: u32,
    rec: Record,
}

/// What accepting rows needs and collects.
struct Acc<'a, H: PlanHost> {
    host: &'a H,
    printer: &'a reyin_model::ids::PrinterId,
    doc: &'a LabelDocument,
    options: &'a reyin_model::options::PrintOptions,
    pinned: OffsetDateTime,
    generic: bool,
    masked: &'a BTreeSet<String>,
    sample_rows: usize,
    line_of: &'a BTreeMap<u64, u64>,
    ready: Vec<(u32, u32, Record)>,
    sample: Vec<SamplePreview>,
    invalid_rows: Vec<InvalidRow>,
}

impl<H: PlanHost> Acc<'_, H> {
    fn invalid(&mut self, row_no: u32, kind: IssueKind, code: ErrorCode) {
        push_invalid(
            &mut self.invalid_rows,
            self.line_of,
            self.generic,
            row_no,
            kind,
            code,
            None,
        );
    }

    /// Take one resolved row: classify a template error, preflight it, keep it or list
    /// it as invalid. Returns whether the row is kept (a dropped row must give its
    /// counter values back).
    ///
    /// Only errors that belong to the row become row issues; any other host error (the
    /// printer vanished, the journal failed) aborts the plan instead of listing every
    /// remaining row as invalid.
    async fn accept(
        &mut self,
        cand: Cand,
        result: Result<ResolvedLabel, reyin_templates::TemplateError>,
    ) -> Result<bool, BatchError> {
        let label = match result {
            Err(e) => {
                let code = reyin_model::Error::from(e).code;
                self.invalid(cand.row_no, IssueKind::Template, code);
                return Ok(false);
            }
            Ok(l) => l,
        };
        match self
            .host
            .preflight_label_at(
                self.printer,
                self.doc,
                &label.document,
                self.options,
                self.pinned,
            )
            .await
        {
            Ok(()) => {
                if self.sample.len() < self.sample_rows {
                    self.sample
                        .push(sample_of(&label.document, cand.row_no, self.masked));
                }
                self.ready.push((cand.row_no, cand.copies, cand.rec));
                Ok(true)
            }
            Err(e) => {
                let kind = match e.code {
                    ErrorCode::EQrDoesNotFit | ErrorCode::EQrVerifyFailed => IssueKind::QrFit,
                    ErrorCode::EUnsupportedOption
                    | ErrorCode::EInvalidDocument
                    | ErrorCode::EUnsupportedFormat
                    | ErrorCode::EDocumentTooLarge => IssueKind::PrinterLimit,
                    _ => return Err(BatchError::Core(e)),
                };
                self.invalid(cand.row_no, kind, e.code);
                Ok(false)
            }
        }
    }
}

/// Plan a batch.
///
/// `origin` decides trust. Values are untrusted unless the origin was built from an
/// [`EditorTypedProof`](crate::EditorTypedProof) (records typed in the editor, no data
/// source) and `spec.untrusted_values` is also false; nothing else, and no flag in the
/// records, lowers it. A local-file origin needs records with reader provenance.
///
/// Resolution runs in windows of at most 1,000 physical labels (rows times their
/// copies, at least one row), so at one copy a window is 1,000 records. `budget` bounds
/// the time and carries the cancel token; it is checked between windows. The call writes
/// nothing anywhere.
///
/// When no row can print the call still succeeds: the plan lists the refused rows, has no
/// chunk and is not startable (`ready` is 0).
///
/// # Errors
/// `InvalidSpec` (`header`, `rows`, `template`, `origin`, range, copies), `TooLarge`
/// (`rows`, `physical_labels`, `record`, `records`), `Template` for a structural
/// template error (every row would fail alike), `Core` when a host query fails or a
/// preflight fails for a reason that is not about one row (the plan fails closed), and
/// the data layer's cancel or timeout.
pub async fn plan_batch<H: PlanHost>(
    host: &H,
    engine: &Engine,
    mut spec: BatchSpec,
    config: &BatchConfig,
    origin: PlanOrigin,
    budget: &Budget,
) -> Result<BatchPlan, BatchError> {
    config.validate()?;
    let clock = budget.start();
    clock.check()?;
    let hd = spec.records.header_decision;
    if hd.needs_confirmation && !spec.header_confirmed {
        return Err(BatchError::InvalidSpec { field: "header" });
    }
    let src = &spec.records.source;
    let has_provenance = src.byte_len != 0 || !src.sha256.is_empty() || src.name.is_some();
    if (origin.is_local_file() && !has_provenance) || (origin.is_editor_typed() && has_provenance) {
        return Err(BatchError::InvalidSpec { field: "origin" });
    }
    let untrusted = !(origin.is_editor_typed() && !spec.untrusted_values);
    let sel = spec.select()?;
    let copies = spec.copies;
    let per_chunk = rows_per_chunk(spec.chunk_size, copies)?;
    let pinned = spec.render_time.unwrap_or_else(OffsetDateTime::now_utc);

    let doc = match &spec.template {
        TemplateRef::Document(d) => (**d).clone(),
        TemplateRef::Id(id) => host
            .template(id)
            .await?
            .ok_or(BatchError::InvalidSpec { field: "template" })?,
    };
    if !doc.validate().is_empty() {
        return Err(BatchError::Template("invalid label structure".into()));
    }
    let kinds = KeyKinds::of(&doc.variables);
    let generic = !kinds.secret_keys().is_empty();
    let limits = AppliedLimits {
        copies,
        rows_per_chunk: per_chunk,
        labels_per_chunk: MAX_LABELS_PER_CHUNK,
        max_rows: MAX_ROWS,
        max_labels: MAX_LABELS,
        max_chunk_record_bytes: MAX_CHUNK_RECORD_BYTES,
    };
    let line_of: BTreeMap<u64, u64> = spec
        .records
        .rows
        .iter()
        .map(|o| (o.row_no(), o.line))
        .collect();

    // Rows the data layer already refused.
    let mut invalid_rows: Vec<InvalidRow> = spec
        .records
        .skipped
        .iter()
        .filter(|s| spec.range.as_ref().is_none_or(|r| r.contains(s.row_no)))
        .filter_map(|s| {
            // The first error the data layer listed says which value and why.
            let first = s
                .issues
                .iter()
                .find(|i| i.severity == reyin_data::Severity::Error);
            let mut issue = RowIssue::new(
                IssueKind::Data,
                ErrorCode::EInvalidDocument,
                first.and_then(|i| i.key.as_deref()),
                generic,
            );
            if let Some(i) = first {
                issue = issue.with_data_code(&i.code);
            }
            Some(InvalidRow {
                row_no: u32::try_from(s.row_no).ok()?,
                source_line: Some(s.origin.line),
                issue,
            })
        })
        .collect();
    let skipped_count = invalid_rows.len();

    // Batch-level gates, run whatever the origin (as a pack plan does): raw
    // printer-command elements are refused for every batch, editor-typed and trusted
    // included; the driver gate is relaxed only for a user-started local file, which then
    // gets the escape-only notice. Values that are trusted lower only the per-row checks.
    let mut blocking = Vec::new();
    let mut notices = Vec::new();
    {
        if let Some(path) = raw_element_path(&doc.elements) {
            blocking.push(BlockingIssue {
                slug: SLUG_RAW_ELEMENT_IN_UNTRUSTED_BATCH,
                printer: None,
                element: Some(path),
            });
        }
        let safe = host.automation_safe(&spec.printer).await?;
        if !safe {
            if origin.is_local_file() {
                notices.push(Notice {
                    slug: SLUG_ESCAPE_ONLY_DRIVER,
                    printer: spec.printer.clone(),
                    text: ESCAPE_ONLY_TEXT,
                });
                notices.push(Notice {
                    slug: SLUG_LABEL_COUNT_UNPROVEN,
                    printer: spec.printer.clone(),
                    text: LABEL_COUNT_UNPROVEN_TEXT,
                });
            } else {
                blocking.push(BlockingIssue {
                    slug: SLUG_DRIVER_NOT_AUTOMATION_SAFE,
                    printer: Some(spec.printer.clone()),
                    element: None,
                });
            }
        }
    }
    let contains_secrets = spec.records.contains_secrets;
    let meta = PlanMeta {
        printer: spec.printer.clone(),
        options: spec.options.clone(),
        title: spec.title.clone(),
        reprint_safe: spec.reprint_safe,
        idempotency_key: spec.idempotency_key.clone(),
        copies,
        chunk_size: spec.chunk_size,
        // A digest of a file with secrets is refused by the journal (CORE-S1).
        source_sha256: (!contains_secrets && !spec.records.source.sha256.is_empty())
            .then(|| spec.records.source.sha256.clone()),
        mapping_sha256: (!spec.records.mapping_sha256.is_empty())
            .then(|| spec.records.mapping_sha256.clone()),
        digest: String::new(),
    };
    let base = |ready: u32, physical: u64, invalid: u32, chunks: u32| Preview {
        selected: sel.selected,
        ready,
        invalid,
        physical_labels: physical,
        chunks,
        sample: Vec::new(),
        invalid_rows: Vec::new(),
        counters: Vec::new(),
        contains_secrets,
        render_time: pinned,
        limits: limits.clone(),
        untrusted_values: untrusted,
        origin: origin.kind(),
        blocking: Vec::new(),
        notices: Vec::new(),
        startable: true,
    };
    if !blocking.is_empty() {
        // No row is checked when the batch is blocked, so `ready` is 0 here: it is
        // "rows that passed pre-validation", and none was validated.
        invalid_rows.sort_by_key(|r| r.row_no);
        invalid_rows.truncate(MAX_LISTED_INVALID);
        let mut preview = base(0, 0, sel.invalid, 0);
        preview.invalid_rows = invalid_rows;
        preview.blocking = blocking;
        preview.notices = notices;
        preview.startable = false;
        return Ok(BatchPlan {
            preview,
            template: doc,
            rows: Vec::new(),
            chunks: Vec::new(),
            meta: PlanMeta {
                digest: String::new(),
                ..meta
            },
        });
    }
    if sel.ready.is_empty() {
        // Nothing can print: still a plan, listing the rows that were refused, so a person
        // reads which rows and why instead of one field name.
        let preview = base(0, 0, sel.invalid, 0);
        return Ok(unprintable(preview, invalid_rows, notices, doc, meta));
    }

    // Quantities: copies of every row, and the physical label total, on counts only.
    let mut rows_c: Vec<(crate::ReadyRow, u32)> = Vec::with_capacity(sel.ready.len());
    let mut physical_total = 0u64;
    for r in &sel.ready {
        let c = match spec.quantities.as_ref().and_then(|q| q.get(r.row_no)) {
            None => copies,
            Some(0) => {
                push_invalid(
                    &mut invalid_rows,
                    &line_of,
                    generic,
                    r.row_no,
                    IssueKind::Data,
                    ErrorCode::EInvalidDocument,
                    None,
                );
                continue;
            }
            Some(q) => match u32::try_from(q)
                .ok()
                .filter(|&q| q <= spec.quantities.as_ref().map_or(0, |x| x.ceiling()))
            {
                Some(q) => q,
                None => {
                    push_invalid(
                        &mut invalid_rows,
                        &line_of,
                        generic,
                        r.row_no,
                        IssueKind::QuantityOverCeiling,
                        ErrorCode::EDocumentTooLarge,
                        None,
                    );
                    continue;
                }
            },
        };
        physical_total += u64::from(c);
        if physical_total > MAX_LABELS {
            return Err(BatchError::TooLarge {
                what: "physical_labels",
                limit: MAX_LABELS,
            });
        }
        rows_c.push((*r, c));
    }

    // Shape scan: bounded, allocation-free, before any value is copied or rewritten.
    let mut approx_total = 0usize;
    let mut taken: Vec<Record> = std::mem::take(&mut spec.records.records);
    let mut shaped = Vec::with_capacity(rows_c.len());
    for (n, (r, c)) in rows_c.iter().enumerate() {
        if n % 4096 == 0 {
            clock.check()?;
        }
        let s = policy::shape(&taken[r.index]);
        if !s.ok {
            push_invalid(
                &mut invalid_rows,
                &line_of,
                generic,
                r.row_no,
                IssueKind::Data,
                ErrorCode::EDocumentTooLarge,
                None,
            );
            continue;
        }
        // Six bytes per character is the worst case of the escaped form: a coarse guard
        // before anything is rewritten; the exact check follows the policy pass.
        if s.approx_bytes > MAX_CHUNK_RECORD_BYTES.saturating_mul(6) {
            return Err(BatchError::TooLarge {
                what: "record",
                limit: MAX_CHUNK_RECORD_BYTES as u64,
            });
        }
        approx_total = approx_total.saturating_add(s.approx_bytes);
        if approx_total > MAX_RECORD_BYTES.saturating_mul(6) {
            return Err(BatchError::TooLarge {
                what: "records",
                limit: MAX_RECORD_BYTES as u64,
            });
        }
        shaped.push((*r, *c));
    }

    // The control-character policy.
    let mut candidates: Vec<Cand> = Vec::with_capacity(shaped.len());
    for (n, (r, c)) in shaped.iter().enumerate() {
        if n % 4096 == 0 {
            clock.check()?;
        }
        let mut rec = std::mem::take(&mut taken[r.index]);
        match policy::normalise(&mut rec, &kinds, config.control_chars(), untrusted) {
            Ok(()) => candidates.push(Cand {
                row_no: r.row_no,
                copies: *c,
                rec,
            }),
            Err(Fault::Control(key)) => push_invalid(
                &mut invalid_rows,
                &line_of,
                generic,
                r.row_no,
                IssueKind::Control,
                ErrorCode::EInvalidDocument,
                key.as_deref(),
            ),
        }
    }
    drop(taken);
    {
        // Exact size check of what will actually be stored and sent.
        let planned: Vec<PlannedRow> = candidates
            .iter()
            .map(|c| PlannedRow::new(c.row_no, record_bytes(&c.rec)).with_copies(c.copies))
            .collect();
        if !planned.is_empty() {
            plan_chunks(&planned, copies, spec.chunk_size)?;
        }
    }

    // Resolution against the shared context with the pinned time.
    let template_id = doc.id.to_string();
    let snapshot = host.peek_counters(&template_id).await?;
    let mut counters = snapshot.clone();
    let mut consumed: BTreeSet<String> = BTreeSet::new();
    let mut ctx = RenderContext::fixed().with_untrusted_values(untrusted);
    ctx.now = pinned;
    // The same shared zone as core print (labels::prepare), so the preview text and the
    // printed text agree on a date near midnight.
    ctx.timezone = reyin_templates::local_timezone();
    let masked = masked_ids(&doc, kinds.secret_keys());
    let sample_rows = usize::from(config.preview_rows).min(MAX_SAMPLE_ROWS);
    // A counter template resolves row by row (every copy in turn, as core does) so a
    // row that is dropped gives its counter values back; others resolve a window at once.
    let per_row_path = has_counter(&doc);
    let mut acc = Acc {
        host,
        printer: &spec.printer,
        doc: &doc,
        options: &spec.options,
        pinned,
        generic,
        masked: &masked,
        sample_rows,
        line_of: &line_of,
        ready: Vec::with_capacity(candidates.len()),
        sample: Vec::new(),
        invalid_rows,
    };

    let mut pending = candidates.into_iter().peekable();
    loop {
        clock.check()?;
        let mut batch: Vec<Cand> = Vec::new();
        let mut labels = 0u32;
        while let Some(next) = pending.peek() {
            if !batch.is_empty() && labels + next.copies > MAX_LABELS_PER_CHUNK {
                break;
            }
            labels += next.copies;
            batch.extend(pending.next());
        }
        if batch.is_empty() {
            break;
        }
        host.window_resolved(batch.len(), labels);
        if per_row_path {
            for cand in batch {
                let before = counters.clone();
                let mut first: Option<ResolvedLabel> = None;
                let mut failed = None;
                for copy in 0..cand.copies {
                    ctx.counters = CounterSource::Local(counters.clone());
                    let out = engine
                        .resolve_records(&doc, std::slice::from_ref(&cand.rec), &mut ctx)
                        .map_err(|e| structural(&e))?;
                    consumed.extend(out.counters_next.keys().cloned());
                    counters.extend(out.counters_next);
                    match out.outcomes.into_iter().next().map(|o| o.result) {
                        Some(Ok(label)) if copy == 0 => first = Some(label),
                        Some(Ok(_)) => {}
                        Some(Err(e)) => {
                            failed = Some(e);
                            break;
                        }
                        None => break,
                    }
                }
                let result = match (failed, first) {
                    (Some(e), _) => Err(e),
                    (None, Some(label)) => Ok(label),
                    (None, None) => {
                        return Err(BatchError::Template("no label was produced".into()));
                    }
                };
                if !acc.accept(cand, result).await? {
                    counters = before;
                }
            }
        } else {
            // Move the records out for the call and back after it: no copy is made.
            let records: Vec<Record> = batch
                .iter_mut()
                .map(|c| std::mem::take(&mut c.rec))
                .collect();
            ctx.counters = CounterSource::Local(counters.clone());
            let out = engine
                .resolve_records(&doc, &records, &mut ctx)
                .map_err(|e| structural(&e))?;
            for ((mut cand, rec), outcome) in batch.into_iter().zip(records).zip(out.outcomes) {
                cand.rec = rec;
                acc.accept(cand, outcome.result).await?;
            }
        }
    }

    let Acc {
        ready,
        sample,
        mut invalid_rows,
        ..
    } = acc;
    if ready.is_empty() {
        let invalid_total = sel.invalid + (invalid_rows.len() - skipped_count) as u32;
        let preview = base(0, 0, invalid_total, 0);
        return Ok(unprintable(preview, invalid_rows, notices, doc, meta));
    }
    let planned: Vec<PlannedRow> = ready
        .iter()
        .map(|(n, c, r)| PlannedRow::new(*n, record_bytes(r)).with_copies(*c))
        .collect();
    let chunks = plan_chunks(&planned, copies, spec.chunk_size)?;
    let physical: u64 = ready.iter().map(|(_, c, _)| u64::from(*c)).sum();

    let invalid_total = sel.invalid + (invalid_rows.len() - skipped_count) as u32;
    invalid_rows.sort_by_key(|r| r.row_no);
    invalid_rows.truncate(MAX_LISTED_INVALID);
    let counter_previews = consumed
        .iter()
        .filter_map(|name| {
            Some(CounterPreview {
                name: name.clone(),
                first: snapshot.get(name).copied(),
                next_after: *counters.get(name)?,
                illustrative: true,
            })
        })
        .collect();

    let mut preview = base(
        ready.len() as u32,
        physical,
        invalid_total,
        chunks.len() as u32,
    );
    preview.sample = sample;
    preview.invalid_rows = invalid_rows;
    preview.counters = counter_previews;
    preview.notices = notices;
    let digest = plan_digest(
        &doc,
        &meta,
        spec.render_time,
        (origin.is_local_file(), contains_secrets),
        &ready,
        kinds.secret_keys(),
    );
    Ok(BatchPlan {
        preview,
        template: doc,
        rows: ready.into_iter().map(|(n, _, r)| (n, r)).collect(),
        chunks,
        meta: PlanMeta { digest, ..meta },
    })
}

/// A plan with no row that can print: not startable, no chunks, and the refused rows
/// (ordered, at most [`MAX_LISTED_INVALID`]) as the reason.
fn unprintable(
    mut preview: Preview,
    mut invalid_rows: Vec<InvalidRow>,
    notices: Vec<Notice>,
    template: LabelDocument,
    meta: PlanMeta,
) -> BatchPlan {
    invalid_rows.sort_by_key(|r| r.row_no);
    invalid_rows.truncate(MAX_LISTED_INVALID);
    preview.invalid_rows = invalid_rows;
    preview.notices = notices;
    preview.startable = false;
    BatchPlan {
        preview,
        template,
        rows: Vec::new(),
        chunks: Vec::new(),
        meta: PlanMeta {
            digest: String::new(),
            ..meta
        },
    }
}

/// The hash behind [`BatchPlan::digest`]. Every part is length-prefixed by its JSON form,
/// so no two inputs share a byte stream. Secret variable values are skipped; when the data
/// is marked secret without naming the variables, no record value is hashed at all (a hash
/// of a short secret could be guessed offline from the journal).
fn plan_digest(
    doc: &LabelDocument,
    meta: &PlanMeta,
    spec_time: Option<OffsetDateTime>,
    (local_file, secrets): (bool, bool),
    ready: &[(u32, u32, Record)],
    secret_keys: &[String],
) -> String {
    use sha2::{Digest as _, Sha256};
    fn put<T: serde::Serialize>(h: &mut Sha256, v: &T) {
        // Serializing these plain types cannot fail; an empty part would still be hashed.
        let bytes = serde_json::to_vec(v).unwrap_or_default();
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(&bytes);
    }
    let mut h = Sha256::new();
    h.update(b"reyin-batch-plan-v1");
    put(&mut h, doc);
    put(&mut h, &meta.printer);
    put(&mut h, &meta.options);
    put(&mut h, &(meta.copies, meta.chunk_size, meta.reprint_safe));
    put(&mut h, &meta.title);
    // The time the caller pinned, not the "now" taken when none was given: a retry that
    // plans a moment later must hash the same (BAT-57). The batch keeps the first time.
    put(
        &mut h,
        &spec_time.map(|t| t.unix_timestamp_nanos().to_string()),
    );
    // Where the start came from, and whether secret values are present (never the values).
    put(&mut h, &(local_file, secrets));
    h.update((ready.len() as u64).to_le_bytes());
    for (row_no, copies, record) in ready {
        put(&mut h, &(row_no, copies));
        if secrets && secret_keys.is_empty() {
            // A caller marked the data secret without saying which variables: no value is
            // known to be public, so none is hashed.
        } else if secret_keys.is_empty() {
            put(&mut h, record);
        } else {
            let public: Record = record
                .iter()
                .filter(|(k, _)| !secret_keys.contains(k))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            put(&mut h, &public);
        }
    }
    format!("{:x}", h.finalize())
}
