//! Merging records into labels: variable values, element walking, counters, dates,
//! secrets.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::fmt;
use std::ops::Deref;

use reyin_model::label::{Element, LabelDocument, VariableDecl, VariableKind};
use reyin_qr::Payload;
use rust_decimal::Decimal;
use time::OffsetDateTime;
use zeroize::Zeroizing;

use crate::Record;
use crate::context::RenderContext;
use crate::error::TemplateError;
use crate::expr::{self, EvalError, Node, Template as ParsedTemplate};
use crate::value::Value;

/// Total output budget for one resolved label document. A template can reference a
/// 64 KiB value from thousands of fields; this caps what one resolution may emit
/// (16 MiB is far beyond any real label, which is mostly asset references).
pub(crate) const MAX_RESOLVED_TOTAL: usize = 16 * 1024 * 1024;

/// Maximum length of a secret value (characters).
pub(crate) const MAX_SECRET_CHARS: usize = 4096;

/// One expression-bearing field of a document, parsed once and cached by [`crate::Engine`].
#[derive(Clone, Debug)]
pub(crate) enum CachedField {
    /// A text template (`text`, `data`, `source`, …).
    Text(Result<ParsedTemplate, expr::ExprParseError>),
    /// A `print_if` condition.
    PrintIf(Result<Node, expr::ExprParseError>),
}

/// What kind of string field an element carries, used when collecting cache entries.
#[derive(Copy, Clone, Debug)]
pub(crate) enum FieldSpec {
    /// Parse as a text template.
    Template,
    /// Parse as a print-if condition.
    PrintIf,
}

/// The element field a template reads, in words a person can read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FieldKind {
    /// A text element's text.
    Text,
    /// A 1D barcode's data.
    Barcode,
    /// A 2D code's data.
    Matrix2d,
    /// An image element's asset reference.
    ImageSource,
    /// A QR code's centre-logo asset reference.
    QrLogo,
    /// A string inside a QR code's structured payload.
    QrPayload,
    /// A counter element's prefix.
    CounterPrefix,
    /// A counter element's suffix.
    CounterSuffix,
    /// A table cell's text.
    TableCell,
    /// An element's `print_if` condition.
    PrintIf,
}

impl FieldKind {
    /// The field in plain words, for a message that names where a variable is used.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Barcode => "barcode data",
            Self::Matrix2d => "2D code data",
            Self::ImageSource => "image source",
            Self::QrLogo => "QR logo",
            Self::QrPayload => "QR code payload",
            Self::CounterPrefix => "counter prefix",
            Self::CounterSuffix => "counter suffix",
            Self::TableCell => "table cell",
            Self::PrintIf => "print condition",
        }
    }
}

/// One expression-bearing field of a document: the element it belongs to, the
/// field kind and the text the template engine reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TemplateField {
    /// The element's id, as written in the document.
    pub element_id: String,
    /// The field of that element.
    pub field: FieldKind,
    /// The text that may carry `{{…}}` placeholders (or the `print_if` expression).
    pub text: String,
}

/// One field found by [`collect_fields`], with its encoded cache path.
pub(crate) struct FieldVisit {
    /// The encoded cache key.
    pub(crate) path: String,
    /// The element's id.
    pub(crate) element_id: String,
    /// The field kind.
    pub(crate) field: FieldKind,
    /// How the field is parsed.
    pub(crate) spec: FieldSpec,
    /// The field's text.
    pub(crate) text: String,
}

/// Cache-key namespace for `print_if` conditions, so they never collide with the
/// element's own text field (or an element id that contains dots).
pub(crate) const PRINT_IF_KEY: &str = "\u{1f}printIf";

// Length-prefix the element namespace: IDs may themselves contain dots or the
// print-if separator. Prefix-free encoding keeps field suffixes unambiguous.
pub(crate) fn field_root(id: &str) -> String {
    format!("{}:{id}", id.len())
}

fn payload_segment(key: &str) -> String {
    key.replace('~', "~0").replace('.', "~1")
}

/// Every expression-bearing field of a document, in document order (groups
/// included), as a [`TemplateField`]. This is the one list a caller uses to find
/// which fields can reference a variable; the template engine's own parse cache
/// is built from the same walk.
#[must_use]
pub fn document_fields(doc: &LabelDocument) -> Vec<TemplateField> {
    let mut out = Vec::new();
    collect_fields(doc, |visit| {
        out.push(TemplateField {
            element_id: visit.element_id,
            field: visit.field,
            text: visit.text,
        });
    });
    out
}

/// Collect every expression-bearing field of a document, keyed by an encoded path.
///
/// Keys are `element-id`, `element-id.field`, `element-id.rows.R.C` for table cells and
/// `element-id.payload.<dotted-json-path>` for QR payload strings. Element ids are
/// unique in a valid document (`LabelDocument::validate`).
pub(crate) fn collect_fields(doc: &LabelDocument, mut push: impl FnMut(FieldVisit)) {
    fn walk(els: &[Element], push: &mut impl FnMut(FieldVisit)) {
        for el in els {
            let id = field_root(&el.common().id);
            let element_id = el.common().id.clone();
            if let Some(cond) = &el.common().print_if {
                push(FieldVisit {
                    path: format!("{id}{PRINT_IF_KEY}"),
                    element_id: element_id.clone(),
                    field: FieldKind::PrintIf,
                    spec: FieldSpec::PrintIf,
                    text: cond.clone(),
                });
            }
            match el {
                Element::Text(e) => push(FieldVisit {
                    path: id,
                    element_id,
                    field: FieldKind::Text,
                    spec: FieldSpec::Template,
                    text: e.text.clone(),
                }),
                Element::Barcode(e) => push(FieldVisit {
                    path: id,
                    element_id,
                    field: FieldKind::Barcode,
                    spec: FieldSpec::Template,
                    text: e.data.clone(),
                }),
                Element::Matrix2d(e) => push(FieldVisit {
                    path: id,
                    element_id,
                    field: FieldKind::Matrix2d,
                    spec: FieldSpec::Template,
                    text: e.data.clone(),
                }),
                Element::Image(e) => push(FieldVisit {
                    path: id,
                    element_id,
                    field: FieldKind::ImageSource,
                    spec: FieldSpec::Template,
                    text: e.source.clone(),
                }),
                Element::Qr(e) => {
                    if let Some(logo) = &e.logo {
                        push(FieldVisit {
                            path: format!("{id}.logo"),
                            element_id: element_id.clone(),
                            field: FieldKind::QrLogo,
                            spec: FieldSpec::Template,
                            text: logo.clone(),
                        });
                    }
                    collect_payload_strings(
                        &e.payload,
                        element_id,
                        id.clone(),
                        String::new(),
                        push,
                    );
                }
                Element::Date(_) | Element::Line(_) | Element::Rect(_) | Element::Ellipse(_) => {}
                Element::Counter(e) => {
                    push(FieldVisit {
                        path: format!("{id}.prefix"),
                        element_id: element_id.clone(),
                        field: FieldKind::CounterPrefix,
                        spec: FieldSpec::Template,
                        text: e.prefix.clone(),
                    });
                    push(FieldVisit {
                        path: format!("{id}.suffix"),
                        element_id,
                        field: FieldKind::CounterSuffix,
                        spec: FieldSpec::Template,
                        text: e.suffix.clone(),
                    });
                }
                Element::Table(e) => {
                    for (r, row) in e.rows.iter().enumerate() {
                        for (c, cell) in row.iter().enumerate() {
                            push(FieldVisit {
                                path: format!("{id}.rows.{r}.{c}"),
                                element_id: element_id.clone(),
                                field: FieldKind::TableCell,
                                spec: FieldSpec::Template,
                                text: cell.text.clone(),
                            });
                        }
                    }
                }
                Element::Group(e) => walk(&e.children, push),
                // Raw printer commands are never parsed or substituted (CUR-01): a
                // value merged into them would be a printer-command injection.
                // `scan_raw_elements` refuses `{{` inside them instead.
                Element::RawPassthrough(_) => {}
                // Element is non_exhaustive: an unknown element has no fields the
                // template knows how to substitute.
                _ => {}
            }
        }
    }
    walk(&doc.elements, &mut push);
}

fn collect_payload_strings(
    v: &serde_json::Value,
    element_id: String,
    id: String,
    path: String,
    push: &mut impl FnMut(FieldVisit),
) {
    match v {
        serde_json::Value::String(s) => {
            if s.contains("{{") {
                push(FieldVisit {
                    path: format!("{id}.payload{path}"),
                    element_id,
                    field: FieldKind::QrPayload,
                    spec: FieldSpec::Template,
                    text: s.clone(),
                });
            }
        }
        serde_json::Value::Array(items) => {
            for (i, item) in items.iter().enumerate() {
                collect_payload_strings(
                    item,
                    element_id.clone(),
                    id.clone(),
                    format!("{path}.{i}"),
                    push,
                );
            }
        }
        serde_json::Value::Object(map) => {
            for (k, item) in map {
                collect_payload_strings(
                    item,
                    element_id.clone(),
                    id.clone(),
                    format!("{path}.{}", payload_segment(k)),
                    push,
                );
            }
        }
        _ => {}
    }
}

/// A `LabelDocument` with everything merged: no `{{…}}` placeholders remain, `print_if`
/// conditions are evaluated, and counters and dates hold concrete values.
#[derive(Clone, PartialEq)]
pub struct ResolvedLabel {
    /// The resolved document. Keeps the template's id and metadata (deterministic
    /// reprints compare equal), with substituted fields and rewritten date/counter
    /// elements (both become text elements with the concrete value).
    pub document: LabelDocument,
    /// Whether any value merged into this label came from a `secret` variable.
    pub contains_secrets: bool,
}

impl ResolvedLabel {
    /// The text of the text element with this id (searching nested groups), if any.
    ///
    /// Useful in tests and for quick previews; full access goes through
    /// [`ResolvedLabel::document`].
    pub fn text_of(&self, element_id: &str) -> Option<&str> {
        fn find<'a>(els: &'a [Element], id: &str) -> Option<&'a str> {
            for el in els {
                match el {
                    Element::Text(t) if t.common.id == id => return Some(&t.text),
                    Element::Group(g) => {
                        if let Some(t) = find(&g.children, id) {
                            return Some(t);
                        }
                    }
                    _ => {}
                }
            }
            None
        }
        find(&self.document.elements, element_id)
    }
}

impl Deref for ResolvedLabel {
    type Target = LabelDocument;
    fn deref(&self) -> &LabelDocument {
        &self.document
    }
}

impl fmt::Debug for ResolvedLabel {
    /// Secret values never appear in debug output.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.contains_secrets {
            f.debug_struct("ResolvedLabel")
                .field("document", &"<redacted: contains secrets>")
                .field("contains_secrets", &true)
                .finish()
        } else {
            f.debug_struct("ResolvedLabel")
                .field("document", &self.document)
                .field("contains_secrets", &false)
                .finish()
        }
    }
}

/// The result of resolving a template against a set of records.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolveOutcome {
    /// One label per record, in record order.
    pub labels: Vec<ResolvedLabel>,
    /// Counter name → last value used, sorted by name. `reyin-core` journals these so
    /// the next job continues where this one stopped.
    pub counters_used: Vec<(String, u64)>,
    /// Next local value per consumed counter, including its declared step. The
    /// caller persists this before printing so the next job cannot reuse values.
    pub counters_next: BTreeMap<String, i64>,
    /// Whether any label contains secret values.
    pub contains_secrets: bool,
}

/// One record's result from Engine::resolve_records.
#[derive(Debug)]
pub struct RecordOutcome {
    /// Zero-based index of the record in the input slice.
    pub index: usize,
    /// The resolved label, or the error this record hit. Counter consumption and
    /// output budget are rolled back on error, so later records are unaffected.
    pub result: Result<ResolvedLabel, TemplateError>,
}

/// Result of Engine::resolve_records: one outcome per input record, in order,
/// plus the job-wide counter values.
#[derive(Debug)]
pub struct RecordsOutcome {
    /// One outcome per input record, in input order.
    pub outcomes: Vec<RecordOutcome>,
    /// Counter name -> last value used, sorted by name (as in ResolveOutcome).
    /// Only successful records consume counters; journal this even when some
    /// outcomes are errors.
    pub counters_used: Vec<(String, u64)>,
    /// Next local value per consumed counter, including its declared step.
    pub counters_next: BTreeMap<String, i64>,
    /// Whether any successfully resolved label contains secret values.
    pub contains_secrets: bool,
}

/// Per-resolve counter consumption, keyed by counter name.
#[derive(Clone, Default)]
pub(crate) struct CounterState {
    used: BTreeMap<String, u64>,
}

impl CounterState {
    /// The next value for `name`, advancing its consumption by one.
    fn next(
        &mut self,
        name: &str,
        start: i64,
        step: i64,
        block: Option<&crate::CounterBlock>,
    ) -> Result<i64, TemplateError> {
        let index = *self.used.get(name).unwrap_or(&0);
        let value = match block {
            Some(b) => b.value_at(index).ok_or(TemplateError::CounterExhausted {
                name: name.to_string(),
                used: index,
            })?,
            None => i64::try_from(index)
                .ok()
                .and_then(|i| i.checked_mul(step))
                .and_then(|d| start.checked_add(d))
                .ok_or_else(|| TemplateError::InvalidValue {
                    record: 0,
                    key: name.to_string(),
                    reason: "counter value overflowed".into(),
                })?,
        };
        self.used.insert(name.to_string(), index + 1);
        Ok(value)
    }
}

/// The full resolution state for one `Engine::resolve` call.
pub(crate) struct ResolveState<'a> {
    pub(crate) ctx: &'a RenderContext,
    pub(crate) parsed: &'a HashMap<String, CachedField>,
    pub(crate) counters: CounterState,
    counter_starts: HashMap<String, (i64, i64, Option<crate::CounterBlock>)>,
    output: usize,
    /// Elements already logged in this resolve call for styled runs that could not
    /// be carried to the resolved text, so a long batch logs each element once, not
    /// once per record.
    warned_runs: std::collections::HashSet<String>,
}

impl<'a> ResolveState<'a> {
    pub(crate) fn new(ctx: &'a RenderContext, parsed: &'a HashMap<String, CachedField>) -> Self {
        let counter_starts = HashMap::new();
        Self {
            ctx,
            parsed,
            counters: CounterState::default(),
            counter_starts,
            output: 0,
            warned_runs: std::collections::HashSet::new(),
        }
    }

    /// Begin another label while preserving job-wide counter consumption.
    pub(crate) fn begin_label(&mut self) {
        self.output = 0;
    }

    /// Snapshot the counters so a failed record's consumption can be rolled back.
    pub(crate) fn counter_snapshot(&self) -> CounterState {
        self.counters.clone()
    }

    pub(crate) fn restore_counters(&mut self, snapshot: CounterState) {
        self.counters = snapshot;
    }

    /// Record `n` emitted bytes against the per-document output budget.
    fn spend(&mut self, n: usize, element: &str) -> Result<(), TemplateError> {
        self.output = self.output.saturating_add(n);
        if self.output > MAX_RESOLVED_TOTAL {
            return Err(TemplateError::OutputLimit {
                element: element.to_string(),
                limit: MAX_RESOLVED_TOTAL,
            });
        }
        Ok(())
    }

    /// The start/step/pad and optional hub block for a counter name. Declaration (or
    /// element) defaults are recorded the first time the counter is seen.
    fn counter_plan(
        &mut self,
        name: &str,
        default_start: i64,
        default_step: i64,
    ) -> (i64, i64, Option<crate::CounterBlock>) {
        if let Some(plan) = self.counter_starts.get(name) {
            return plan.clone();
        }
        let (start, step, block) = match &self.ctx.counters {
            crate::CounterSource::Local(starts) => (
                starts.get(name).copied().unwrap_or(default_start),
                default_step,
                None,
            ),
            crate::CounterSource::Allocated(blocks) => match blocks.get(name) {
                Some(b) => (b.start, b.step, Some(b.clone())),
                None => (default_start, default_step, None),
            },
        };
        let plan = (start, step, block);
        self.counter_starts.insert(name.to_string(), plan.clone());
        plan
    }

    /// Consume the next value of a counter.
    fn next_counter(
        &mut self,
        name: &str,
        default_start: i64,
        default_step: i64,
        record: usize,
    ) -> Result<i64, TemplateError> {
        let (start, step, block) = self.counter_plan(name, default_start, default_step);
        self.counters
            .next(name, start, step, block.as_ref())
            .map_err(|e| match e {
                TemplateError::InvalidValue { reason, .. } => TemplateError::InvalidValue {
                    record,
                    key: name.to_string(),
                    reason,
                },
                other => other,
            })
    }

    pub(crate) fn counters_next(&self) -> Result<BTreeMap<String, i64>, TemplateError> {
        self.counters
            .used
            .iter()
            .map(|(name, count)| {
                let (start, step, _) = self.counter_starts.get(name).ok_or_else(|| {
                    TemplateError::InvalidDocument(format!("counter `{name}` has no plan"))
                })?;
                let next = i64::try_from(*count)
                    .ok()
                    .and_then(|n| n.checked_mul(*step))
                    .and_then(|n| start.checked_add(n))
                    .ok_or_else(|| {
                        TemplateError::InvalidDocument(format!(
                            "counter `{name}` next value overflowed"
                        ))
                    })?;
                Ok((name.clone(), next))
            })
            .collect()
    }

    /// `counters_used` for the outcome: the last value consumed per counter, sorted.
    pub(crate) fn counters_used(&self) -> Result<Vec<(String, u64)>, TemplateError> {
        let mut out = Vec::with_capacity(self.counters.used.len());
        for (name, count) in &self.counters.used {
            let last_index = count.saturating_sub(1);
            let (start, step, block) = self.counter_starts.get(name).cloned().ok_or_else(|| {
                TemplateError::InvalidDocument(format!("counter `{name}` has no plan"))
            })?;
            let value = match &block {
                Some(b) => b.value_at(last_index).ok_or_else(|| {
                    TemplateError::InvalidDocument(format!("counter `{name}` plan is inconsistent"))
                })?,
                None => i64::try_from(last_index)
                    .ok()
                    .and_then(|i| i.checked_mul(step))
                    .and_then(|d| start.checked_add(d))
                    .ok_or_else(|| {
                        TemplateError::InvalidDocument(format!("counter `{name}` overflowed"))
                    })?,
            };
            let unsigned = u64::try_from(value).map_err(|_| TemplateError::InvalidValue {
                record: 0,
                key: name.clone(),
                reason: "counter ended at a negative value".into(),
            })?;
            out.push((name.clone(), unsigned));
        }
        Ok(out)
    }
}

/// Build the variable environment for one record.
pub(crate) fn build_env(
    decls: &[VariableDecl],
    record: &Record,
    record_index: usize,
    state: &mut ResolveState<'_>,
) -> Result<(BTreeMap<String, Value>, bool), TemplateError> {
    let mut env = BTreeMap::new();
    let mut has_secret = false;
    for decl in decls {
        let raw = record.get(&decl.key).filter(|v| !v.is_null());
        let value = value_for(decl, raw, record_index, state)?;
        if value.is_secret() {
            has_secret = true;
        }
        env.insert(decl.key.clone(), value);
    }
    Ok((env, has_secret))
}

fn value_for(
    decl: &VariableDecl,
    raw: Option<&serde_json::Value>,
    record_index: usize,
    state: &mut ResolveState<'_>,
) -> Result<Value, TemplateError> {
    let key = decl.key.as_str();
    let missing = || TemplateError::MissingRequired {
        record: record_index + 1,
        key: key.to_string(),
    };
    let invalid = |reason: String| TemplateError::InvalidValue {
        record: record_index + 1,
        key: key.to_string(),
        reason,
    };
    match &decl.kind {
        VariableKind::Text { max_len } | VariableKind::Multiline { max_len } => {
            let s = match raw {
                Some(serde_json::Value::String(s)) => s.clone(),
                Some(_) => return Err(invalid("expected a string".into())),
                None => match &decl.default {
                    Some(serde_json::Value::String(s)) => s.clone(),
                    Some(_) => return Err(invalid("default is not a string".into())),
                    None => {
                        if decl.required {
                            return Err(missing());
                        }
                        String::new()
                    }
                },
            };
            if let Some(max) = max_len {
                let chars = s.chars().count() as u64;
                if chars > u64::from(*max) {
                    return Err(invalid(format!("is {chars} characters, at most {max} fit")));
                }
            }
            Ok(Value::Text(s))
        }
        VariableKind::Number { pattern } => {
            if let Some(p) = pattern {
                expr::check_number_pattern(p).map_err(invalid)?;
            }
            let n = match raw {
                Some(v) => json_number(v).ok_or_else(|| invalid("expected a number".into()))?,
                None => match &decl.default {
                    Some(v) => {
                        json_number(v).ok_or_else(|| invalid("default is not a number".into()))?
                    }
                    None => {
                        if decl.required {
                            return Err(missing());
                        }
                        return Ok(Value::Text(String::new()));
                    }
                },
            };
            Ok(Value::Num(n))
        }
        VariableKind::Date { rule } => {
            // A value bound to the variable (a data column, a call, a stored record) wins over
            // the rule; the rule supplies the date only when the record has none.
            let default = decl.default.clone().filter(|value| !value.is_null());
            let bound = raw.filter(|value| !value.is_null()).cloned().or(default);
            let s = match bound {
                Some(serde_json::Value::String(s)) => s,
                Some(_) => return Err(invalid("expected a date string".into())),
                None => {
                    if let Some(rule) = rule {
                        let dt = expr::eval_date_rule(rule, state.ctx.now, state.ctx.timezone)
                            .map_err(invalid)?;
                        return Ok(Value::Date(dt));
                    }
                    if decl.required {
                        return Err(missing());
                    }
                    return Ok(Value::Text(String::new()));
                }
            };
            let dt = parse_user_date(&s, state.ctx).ok_or_else(|| {
                invalid("expected RFC 3339 (`2026-11-01T10:00:00Z`) or `YYYY-MM-DD`".into())
            })?;
            Ok(Value::Date(dt))
        }
        VariableKind::Counter { start, step, pad } => {
            let value = state.next_counter(key, *start, *step, record_index)?;
            Ok(Value::Text(pad_counter(value, *pad)))
        }
        VariableKind::Choice { options } => {
            let s = match raw {
                Some(serde_json::Value::String(s)) => s.clone(),
                Some(_) => return Err(invalid("expected a string".into())),
                None => match &decl.default {
                    Some(serde_json::Value::String(s)) => s.clone(),
                    Some(_) => return Err(invalid("default is not a string".into())),
                    None => {
                        if decl.required {
                            return Err(missing());
                        }
                        String::new()
                    }
                },
            };
            if !options.contains(&s) {
                return Err(invalid(format!(
                    "is not one of the {} declared options",
                    options.len()
                )));
            }
            Ok(Value::Text(s))
        }
        VariableKind::Boolean => {
            let b = match raw {
                Some(serde_json::Value::Bool(b)) => *b,
                Some(serde_json::Value::String(s)) => match s.as_str() {
                    "true" | "1" | "yes" | "on" => true,
                    "false" | "0" | "no" | "off" => false,
                    _ => return Err(invalid("expected true or false".into())),
                },
                Some(_) => return Err(invalid("expected a boolean".into())),
                None => match &decl.default {
                    Some(serde_json::Value::Bool(b)) => *b,
                    Some(_) => return Err(invalid("default is not a boolean".into())),
                    None => {
                        if decl.required {
                            return Err(missing());
                        }
                        return Ok(Value::Text(String::new()));
                    }
                },
            };
            Ok(Value::Bool(b))
        }
        VariableKind::Image => {
            let s = match raw {
                Some(serde_json::Value::String(s)) => s.clone(),
                Some(_) => return Err(invalid("expected an asset reference".into())),
                None => match &decl.default {
                    Some(serde_json::Value::String(s)) => s.clone(),
                    Some(_) => return Err(invalid("default is not a string".into())),
                    None => {
                        if decl.required {
                            return Err(missing());
                        }
                        String::new()
                    }
                },
            };
            if !s.is_empty() && !is_asset_hash(&s) {
                return Err(invalid(
                    "expected an asset reference (`sha256:` + 64 hex digits)".into(),
                ));
            }
            Ok(Value::Text(s))
        }
        VariableKind::Secret { multiline } => {
            let s = match raw {
                Some(serde_json::Value::String(s)) => s.clone(),
                Some(_) => return Err(invalid("expected a string".into())),
                None => {
                    if decl.required {
                        return Err(missing());
                    }
                    return Ok(Value::Text(String::new()));
                }
            };
            // A line break is accepted only where the variable declares `multiline` (a
            // multi-line key); a single-line secret never carries one.
            if !*multiline && s.contains(['\n', '\r']) {
                return Err(invalid("must be a single line".into()));
            }
            let chars = s.chars().count();
            if chars > MAX_SECRET_CHARS {
                return Err(invalid(format!(
                    "is {chars} characters, at most {MAX_SECRET_CHARS} fit"
                )));
            }
            Ok(Value::Secret(Zeroizing::new(s)))
        }
        VariableKind::Qr => {
            let v = match raw {
                Some(v) => v.clone(),
                None => match &decl.default {
                    Some(v) => v.clone(),
                    None => {
                        if decl.required {
                            return Err(missing());
                        }
                        return Ok(Value::Text(String::new()));
                    }
                },
            };
            let payload: Payload = serde_json::from_value(v)
                .map_err(|_| invalid("not a valid QR payload structure".into()))?;
            let issues = payload.validate();
            let errors: Vec<String> = issues
                .iter()
                .filter(|i| i.severity == reyin_qr::Severity::Error)
                .map(|i| format!("{}: {}", i.field, i.message))
                .collect();
            if !errors.is_empty() {
                return Err(invalid(format!(
                    "QR payload is not encodable: {}",
                    errors.join("; ")
                )));
            }
            Ok(Value::Qr(payload))
        }
        // VariableKind is non_exhaustive: refuse a kind this build cannot map to
        // a value instead of guessing.
        _ => Err(invalid("unsupported variable kind".into())),
    }
}

fn json_number(v: &serde_json::Value) -> Option<Decimal> {
    let n = v.as_number()?;
    if let Some(i) = n.as_i64() {
        Some(Decimal::from(i))
    } else if let Some(u) = n.as_u64() {
        Some(Decimal::from(u))
    } else {
        // Go through the number's own shortest decimal text. Converting the
        // binary f64 directly keeps its noise: 9.99 became 9.9900000000000002...
        let text = n.to_string();
        text.parse::<Decimal>()
            .ok()
            .or_else(|| Decimal::from_scientific(&text).ok())
            // Magnitudes the decimal type cannot hold exactly (1e-30) still map
            // to their nearest value, as before.
            .or_else(|| n.as_f64().and_then(Decimal::from_f64_retain))
    }
}

fn is_asset_hash(s: &str) -> bool {
    let Some(hex) = s.strip_prefix("sha256:") else {
        return false;
    };
    hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether `s` is a date a Date variable reads: RFC 3339, a local date-time or `YYYY-MM-DD`.
/// The editor checks a value with it before keeping it in a label file, so the file
/// never holds a date the engine would refuse, and there is no second date grammar.
pub fn is_date_value(s: &str) -> bool {
    parse_user_date(s, &RenderContext::fixed()).is_some()
}

fn parse_user_date(s: &str, ctx: &RenderContext) -> Option<OffsetDateTime> {
    use time::format_description::well_known::Rfc3339;
    if let Ok(dt) = OffsetDateTime::parse(s, &Rfc3339) {
        return Some(dt);
    }
    static DATE_FMT: std::sync::OnceLock<Vec<time::format_description::FormatItem<'static>>> =
        std::sync::OnceLock::new();
    let fmt = DATE_FMT.get_or_init(|| {
        time::format_description::parse_borrowed::<2>("[year]-[month]-[day]")
            .expect("static format parses")
    });
    // A local date-time without an offset (what the XLSX importer emits) is
    // interpreted in the context time zone, like a date-only value.
    static DATETIME_FMT: std::sync::OnceLock<Vec<time::format_description::FormatItem<'static>>> =
        std::sync::OnceLock::new();
    static DATETIME_MS_FMT: std::sync::OnceLock<
        Vec<time::format_description::FormatItem<'static>>,
    > = std::sync::OnceLock::new();
    let datetime = time::PrimitiveDateTime::parse(
        s,
        DATETIME_FMT.get_or_init(|| {
            time::format_description::parse_borrowed::<2>(
                "[year]-[month]-[day]T[hour]:[minute]:[second]",
            )
            .expect("static format parses")
        }),
    )
    .ok()
    .or_else(|| {
        time::PrimitiveDateTime::parse(
            s,
            DATETIME_MS_FMT.get_or_init(|| {
                time::format_description::parse_borrowed::<2>(
                    "[year]-[month]-[day]T[hour]:[minute]:[second].[subsecond digits:3]",
                )
                .expect("static format parses")
            }),
        )
        .ok()
    });
    if let Some(datetime) = datetime {
        let offset = expr::attach_local(ctx.timezone, datetime.assume_utc());
        return Some(datetime.assume_offset(offset));
    }
    let date = time::Date::parse(s, fmt).ok()?;
    let naive = date.midnight();
    let offset = expr::attach_local(ctx.timezone, naive.assume_utc());
    Some(naive.assume_offset(offset))
}

/// Zero-pad a counter value to `pad` digits (the sign, if any, stays leftmost).
pub(crate) fn pad_counter(value: i64, pad: u8) -> String {
    if pad == 0 {
        return value.to_string();
    }
    let width = usize::from(pad);
    let negative = value < 0;
    let digits = value.unsigned_abs().to_string();
    let sign_len = usize::from(negative);
    let target = width.saturating_sub(sign_len);
    let mut out = String::with_capacity(width.max(digits.len()) + sign_len);
    if negative {
        out.push('-');
    }
    for _ in digits.len()..target {
        out.push('0');
    }
    out.push_str(&digits);
    out
}

/// Substitute one cached text field, enforcing limits.
pub(crate) fn substitute(
    state: &mut ResolveState<'_>,
    key: &str,
    env: &BTreeMap<String, Value>,
) -> Result<String, TemplateError> {
    substitute_pieces(state, key, env, None)
}

/// [`substitute`], also reporting in `pieces` which part of the field's text each
/// part of the result came from.
fn substitute_pieces(
    state: &mut ResolveState<'_>,
    key: &str,
    env: &BTreeMap<String, Value>,
    pieces: Option<&mut Vec<expr::Piece>>,
) -> Result<String, TemplateError> {
    let Some(CachedField::Text(parsed)) = state.parsed.get(key) else {
        return Ok(String::new());
    };
    let parsed = match parsed {
        Ok(t) => t,
        Err(e) => {
            return Err(TemplateError::Eval {
                element: key.to_string(),
                message: e.to_string(),
            });
        }
    };
    let mut out = String::new();
    let mut limits = expr::Limits::new();
    expr::eval_template(parsed, env, state.ctx, &mut limits, &mut out, pieces).map_err(
        |e| match e {
            EvalError::Limit(_) => TemplateError::OutputLimit {
                element: key.to_string(),
                limit: expr::MAX_FIELD_OUTPUT,
            },
            EvalError::Msg(m) => TemplateError::Eval {
                element: key.to_string(),
                message: m,
            },
        },
    )?;
    state.spend(out.len(), key)?;
    Ok(out)
}

/// Evaluate a cached `print_if` condition (default true when absent).
pub(crate) fn print_if(
    state: &mut ResolveState<'_>,
    element_id: &str,
    env: &BTreeMap<String, Value>,
) -> Result<bool, TemplateError> {
    let key = format!("{}{PRINT_IF_KEY}", field_root(element_id));
    let Some(CachedField::PrintIf(parsed)) = state.parsed.get(&key) else {
        return Ok(true);
    };
    let parsed = match parsed {
        Ok(n) => n,
        Err(e) => {
            return Err(TemplateError::Eval {
                element: element_id.to_string(),
                message: e.to_string(),
            });
        }
    };
    expr::eval_print_if(parsed, env, state.ctx).map_err(|e| TemplateError::Eval {
        element: element_id.to_string(),
        message: match e {
            EvalError::Limit(m) | EvalError::Msg(m) => m,
        },
    })
}

/// Resolve every element of a label: `print_if` filtering, text substitution, and
/// date/counter elements rewritten to text with concrete values.
pub(crate) fn resolve_elements(
    state: &mut ResolveState<'_>,
    elements: &[Element],
    env: &BTreeMap<String, Value>,
    record: usize,
) -> Result<Vec<Element>, TemplateError> {
    let mut out = Vec::with_capacity(elements.len());
    for el in elements {
        if let Some(resolved) = resolve_element(state, el, env, record)? {
            out.push(resolved);
        }
    }
    Ok(out)
}

/// Character (Unicode scalar value) index of byte offset `to` in `text`, counted on
/// from an earlier position `at` = (byte offset, character index). `None` when `to`
/// is behind `at`, past the text or inside a character.
fn char_index(text: &str, at: (usize, usize), to: usize) -> Option<(usize, usize)> {
    let between = text.get(at.0..to)?;
    Some((to, at.1 + between.chars().count()))
}

/// Rebuild a text element's styled runs for its resolved text.
///
/// `runs` are the element's own runs, valid for the template text `source` (offsets
/// count characters), and `pieces` say which part of `source` produced each part of
/// `resolved`. Literal text keeps the style of each of its characters. The whole
/// value of a placeholder takes the style of the first run that touches its
/// `{{…}}` tag: the style in force at the opening `{{`, or, when a run only starts
/// inside the tag, that run widened to the whole tag. Text that produced nothing
/// (an empty value, a block that was not taken, the block tags) has no piece, so
/// runs over it shrink.
///
/// The result is sorted and does not overlap, but is not yet canonical. `Err` when
/// the pieces do not describe the two texts; no offset is ever used to cut a string
/// without a check.
fn remap_runs(
    source: &str,
    runs: &[reyin_model::label::TextRun],
    pieces: &[expr::Piece],
    resolved: &str,
) -> Result<Vec<reyin_model::label::TextRun>, &'static str> {
    const BAD: &str = "the resolved text does not line up with the template text";
    let narrow = |n: usize| u32::try_from(n).map_err(|_| BAD);
    let end_of = |run: &reyin_model::label::TextRun| run.start as usize + run.len as usize;
    let mut out = Vec::new();
    let (mut src_at, mut out_at) = ((0usize, 0usize), (0usize, 0usize));
    for piece in pieces {
        if piece.src.is_empty() || piece.out.is_empty() {
            return Err(BAD);
        }
        let s0 = char_index(source, src_at, piece.src.start).ok_or(BAD)?;
        let s1 = char_index(source, s0, piece.src.end).ok_or(BAD)?;
        let o0 = char_index(resolved, out_at, piece.out.start).ok_or(BAD)?;
        let o1 = char_index(resolved, o0, piece.out.end).ok_or(BAD)?;
        (src_at, out_at) = (s1, o1);
        let (s0, s1, o0, o1) = (s0.1, s1.1, o0.1, o1.1);
        // The runs are sorted and do not overlap: the first one that ends after the
        // piece starts is the first that can touch it.
        let first = runs.partition_point(|run| end_of(run) <= s0);
        let mut touching = runs[first..]
            .iter()
            .take_while(|run| (run.start as usize) < s1);
        if piece.literal {
            if s1 - s0 != o1 - o0 {
                return Err(BAD);
            }
            for run in touching {
                let from = (run.start as usize).max(s0);
                let to = end_of(run).min(s1);
                out.push(reyin_model::label::TextRun {
                    start: narrow(o0 + (from - s0))?,
                    len: narrow(to - from)?,
                    ..*run
                });
            }
        } else if let Some(run) = touching.next() {
            out.push(reyin_model::label::TextRun {
                start: narrow(o0)?,
                len: narrow(o1 - o0)?,
                ..*run
            });
        }
    }
    Ok(out)
}

/// Put the resolved `text` into a text element and carry its styled runs over.
///
/// A text without tags that resolves to itself keeps its runs as they are. Any other
/// text gets its runs rebuilt ([`remap_runs`]), then made canonical and validated, so
/// what reaches the renderer always fits the resolved text. `Err` (with the element
/// left in its own style, without runs) when that cannot be done: the element's runs
/// do not fit its own text, the pieces do not line up, or the result breaks a rule
/// such as the run limit.
fn carry_runs(
    e: &mut reyin_model::label::TextElement,
    pieces: &[expr::Piece],
    text: String,
) -> Result<(), String> {
    // The tag-free path does not validate or rewrite the runs: the text is the one
    // they were written for, `Engine::resolve` has already refused a document whose
    // runs are invalid (`LabelDocument::validate`), and the renderer checks them
    // again on every read (`effective_runs`). The element comes out byte for byte
    // as it went in, as it did before runs were carried across placeholders.
    if e.runs.is_empty() || (text == e.text && pieces.iter().all(|piece| piece.literal)) {
        e.text = text;
        return Ok(());
    }
    let built = e
        .validate_runs()
        .and_then(|()| remap_runs(&e.text, &e.runs, pieces, &text).map_err(String::from));
    e.runs.clear();
    e.text = text;
    let mut styled = e.clone();
    styled.runs = built?;
    // Canonical form: merges neighbours and moves a style that now covers the whole
    // text into the element itself.
    styled.normalize();
    styled.validate_runs()?;
    *e = styled;
    Ok(())
}

/// Whether a styled run of a text element starts or ends strictly inside one of the
/// `{{…}}` tags of its parsed text (`Engine::check` warns about it: resolving
/// formats such a tag as a whole).
pub(crate) fn run_boundary_inside_tag(
    el: &reyin_model::label::TextElement,
    parsed: &ParsedTemplate,
) -> bool {
    if el.runs.is_empty() {
        return false;
    }
    let mut tags = Vec::new();
    parsed.tag_ranges(&mut tags);
    let mut at = (0usize, 0usize);
    for tag in tags {
        let Some(open) = char_index(&el.text, at, tag.start) else {
            return false;
        };
        let Some(close) = char_index(&el.text, open, tag.end) else {
            return false;
        };
        at = close;
        let inside = |edge: u64| (open.1 as u64) < edge && edge < close.1 as u64;
        if el.runs.iter().any(|run| {
            let start = u64::from(run.start);
            inside(start) || inside(start + u64::from(run.len))
        }) {
            return true;
        }
    }
    false
}

fn resolve_element(
    state: &mut ResolveState<'_>,
    el: &Element,
    env: &BTreeMap<String, Value>,
    record: usize,
) -> Result<Option<Element>, TemplateError> {
    let id = el.common().id.clone();
    let key = field_root(&id);
    // Raw elements are checked before `print_if`, so a hidden or conditional raw
    // element is refused too (defence in depth: `scan_raw_elements` already ran).
    if let Element::RawPassthrough(e) = el {
        check_raw_element(&e.common.id, &e.data, state.ctx.untrusted_values)?;
    }
    if !print_if(state, &id, env)? {
        return Ok(None);
    }
    let eval_err = |m: String| TemplateError::Eval {
        element: id.clone(),
        message: m,
    };
    let mut resolved = match el {
        Element::Text(e) => {
            let mut e = e.clone();
            // The pieces are only needed to carry styled runs over to the resolved
            // text; a text without runs is resolved exactly as before.
            let mut pieces = Vec::new();
            let wanted = (!e.runs.is_empty()).then_some(&mut pieces);
            let text = substitute_pieces(state, &key, env, wanted)?;
            if let Err(problem) = carry_runs(&mut e, &pieces, text) {
                // Runs that do not fit the resolved text must never reach the
                // renderer: the text prints in the element's own style. The message
                // names a rule, never the text or a value.
                if state.warned_runs.insert(id.clone()) {
                    tracing::warn!(
                        element = %id,
                        problem = %problem,
                        "styled text runs dropped: they could not be carried to the resolved text"
                    );
                }
            }
            Element::Text(e)
        }
        Element::Barcode(e) => {
            let mut e = e.clone();
            e.data = substitute(state, &key, env)?;
            Element::Barcode(e)
        }
        Element::Matrix2d(e) => {
            let mut e = e.clone();
            e.data = substitute(state, &key, env)?;
            Element::Matrix2d(e)
        }
        Element::Image(e) => {
            let mut e = e.clone();
            e.source = substitute(state, &key, env)?;
            Element::Image(e)
        }
        Element::Qr(e) => {
            let mut e = e.clone();
            if e.logo.is_some() {
                let logo = substitute(state, &format!("{key}.logo"), env)?;
                e.logo = if logo.is_empty() { None } else { Some(logo) };
            }
            e.payload = resolve_payload(state, &e.payload, &key, String::new(), env)?;
            // An optional field (a tracking link, say) that is blank leaves the
            // QR payload empty. The code cannot be drawn, and failing here would
            // lose the whole label, so the element is skipped instead.
            let empty = serde_json::from_value::<Payload>(e.payload.clone())
                .map(|payload| payload.serialize().is_empty())
                .unwrap_or(false);
            if empty {
                e.common.hidden = true;
            }
            Element::Qr(e)
        }
        Element::Date(e) => {
            let tz = match &e.timezone {
                Some(name) => RenderContext::timezone(name)
                    .ok_or_else(|| eval_err(format!("unknown time zone `{name}`")))?,
                None => state.ctx.timezone,
            };
            let dt = expr::eval_date_element(state.ctx.now, tz, e.offset.as_deref())
                .map_err(eval_err)?;
            let text = expr::format_date(&e.format, dt, &state.ctx.locale).map_err(eval_err)?;
            state.spend(text.len(), &id)?;
            Element::Text(reyin_model::label::TextElement {
                common: e.common.clone(),
                text,
                font: e.style.font.clone(),
                size_pt: e.style.size_pt,
                weight: e.style.weight,
                italic: false,
                underline: false,
                strikethrough: false,
                align: e.style.align,
                valign: reyin_model::label::VAlign::Top,
                line_spacing: 1.0,
                fit: reyin_model::label::TextFit::None,
                invert: false,
                runs: Vec::new(),
            })
        }
        Element::Counter(e) => {
            let value = state.next_counter(&e.name, e.start, e.step, record)?;
            let prefix = substitute(state, &format!("{key}.prefix"), env)?;
            let suffix = substitute(state, &format!("{key}.suffix"), env)?;
            let text = format!("{prefix}{}{suffix}", pad_counter(value, e.pad));
            state.spend(text.len(), &id)?;
            Element::Text(reyin_model::label::TextElement {
                common: e.common.clone(),
                text,
                font: e.style.font.clone(),
                size_pt: e.style.size_pt,
                weight: e.style.weight,
                italic: false,
                underline: false,
                strikethrough: false,
                align: e.style.align,
                valign: reyin_model::label::VAlign::Top,
                line_spacing: 1.0,
                fit: reyin_model::label::TextFit::None,
                invert: false,
                runs: Vec::new(),
            })
        }
        Element::Table(e) => {
            let mut e = e.clone();
            for (r, row) in e.rows.iter_mut().enumerate() {
                for (c, cell) in row.iter_mut().enumerate() {
                    cell.text = substitute(state, &format!("{key}.rows.{r}.{c}"), env)?;
                }
            }
            Element::Table(e)
        }
        Element::Group(e) => {
            let mut e = e.clone();
            e.children = resolve_elements(state, &e.children, env, record)?;
            Element::Group(e)
        }
        Element::RawPassthrough(e) => {
            // Verbatim: raw data is never template-expanded (CUR-01).
            state.spend(e.data.len(), &id)?;
            Element::RawPassthrough(e.clone())
        }
        Element::Line(_) | Element::Rect(_) | Element::Ellipse(_) => el.clone(),
        // Element is non_exhaustive: fail closed rather than pass through a
        // variant this build cannot resolve.
        _ => return Err(eval_err("unsupported element type".into())),
    };
    // The condition has been evaluated (true): clear it so the renderer, which
    // draws only conditions already settled to `true`, does not drop the element.
    resolved.common_mut().print_if = None;
    Ok(Some(resolved))
}

/// Refuse one raw printer-command element: always when the values are untrusted,
/// and whenever its data contains template syntax (`{{`), which the engine never
/// expands inside raw data.
pub(crate) fn check_raw_element(
    id: &str,
    data: &str,
    untrusted_values: bool,
) -> Result<(), TemplateError> {
    if untrusted_values {
        return Err(TemplateError::RawElementUntrusted {
            element: id.to_string(),
        });
    }
    if data.contains("{{") {
        return Err(TemplateError::RawElementVariables {
            element: id.to_string(),
        });
    }
    Ok(())
}

/// Walk the whole document (groups included, hidden and `print_if` elements
/// included) and refuse raw printer-command elements as [`check_raw_element`] says.
/// Runs before any record is resolved, so a refusal is structural and fails the
/// whole call, never one record.
pub(crate) fn scan_raw_elements(
    elements: &[Element],
    untrusted_values: bool,
) -> Result<(), TemplateError> {
    for el in elements {
        match el {
            Element::RawPassthrough(e) => {
                check_raw_element(&e.common.id, &e.data, untrusted_values)?;
            }
            Element::Group(g) => scan_raw_elements(&g.children, untrusted_values)?,
            _ => {}
        }
    }
    Ok(())
}

/// Substitute the string leaves of a QR payload (variables are allowed inside, e.g.
/// `{"format": "wifi", "ssid": "{{network}}"}`).
fn resolve_payload(
    state: &mut ResolveState<'_>,
    v: &serde_json::Value,
    id: &str,
    path: String,
    env: &BTreeMap<String, Value>,
) -> Result<serde_json::Value, TemplateError> {
    match v {
        serde_json::Value::String(s) => {
            if s.contains("{{") {
                let key = format!("{id}.payload{path}");
                let substituted = substitute(state, &key, env)?;
                Ok(serde_json::Value::String(substituted))
            } else {
                Ok(v.clone())
            }
        }
        serde_json::Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for (i, item) in items.iter().enumerate() {
                out.push(resolve_payload(
                    state,
                    item,
                    id,
                    format!("{path}.{i}"),
                    env,
                )?);
            }
            Ok(serde_json::Value::Array(out))
        }
        serde_json::Value::Object(map) => {
            let mut out = serde_json::Map::with_capacity(map.len());
            for (k, item) in map {
                out.insert(
                    k.clone(),
                    resolve_payload(
                        state,
                        item,
                        id,
                        format!("{path}.{}", payload_segment(k)),
                        env,
                    )?,
                );
            }
            Ok(serde_json::Value::Object(out))
        }
        other => Ok(other.clone()),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn styled(text: &str, runs: serde_json::Value) -> reyin_model::label::TextElement {
        serde_json::from_value(serde_json::json!({
            "id": "t", "frame": {"x": 0, "y": 0, "w": 1, "h": 1}, "text": text, "runs": runs
        }))
        .unwrap()
    }

    fn piece(
        src: std::ops::Range<usize>,
        out: std::ops::Range<usize>,
        literal: bool,
    ) -> expr::Piece {
        expr::Piece { src, out, literal }
    }

    #[test]
    fn remap_refuses_pieces_that_do_not_describe_the_texts() {
        let el = styled(
            "é{{x}}b",
            serde_json::json!([{"start": 0, "len": 2, "weight": 700}]),
        );
        let remap = |pieces: &[expr::Piece], resolved: &str| {
            remap_runs(&el.text, &el.runs, pieces, resolved)
        };
        // The pieces the evaluator reports for the value "ç".
        let good = [
            piece(0..2, 0..2, true),
            piece(2..7, 2..4, false),
            piece(7..8, 4..5, true),
        ];
        let runs = remap(&good, "éçb").unwrap();
        assert_eq!((runs.len(), runs[0].start, runs[0].len), (2, 0, 1));
        assert_eq!((runs[1].start, runs[1].len), (1, 1));
        // A range inside a character, on either side.
        assert!(remap(&[piece(1..2, 0..1, true)], "éçb").is_err());
        assert!(remap(&[piece(0..2, 0..1, true)], "éçb").is_err());
        // A range past the text, on either side.
        assert!(remap(&[piece(0..9, 0..2, true)], "éçb").is_err());
        assert!(remap(&[piece(0..2, 0..9, true)], "éçb").is_err());
        // Pieces that go backwards.
        assert!(remap(&[good[2].clone(), good[0].clone()], "éçb").is_err());
        // Literal text whose output has another number of characters.
        assert!(remap(&[piece(0..2, 0..5, true)], "éçb").is_err());
        // An empty source or output range (a segment without a span).
        assert!(remap(&[piece(0..0, 0..2, false)], "éçb").is_err());
        assert!(remap(&[piece(0..2, 0..0, false)], "éçb").is_err());
    }

    #[test]
    fn carry_drops_runs_it_cannot_carry_and_keeps_the_element_style() {
        let template = styled(
            "é{{x}}b",
            serde_json::json!([{"start": 0, "len": 2, "weight": 700}]),
        );
        // Pieces that do not line up: the text is set, the runs go, the style stays.
        let mut el = template.clone();
        let err = carry_runs(&mut el, &[piece(1..2, 0..1, true)], "éçb".into()).unwrap_err();
        assert!(err.contains("does not line up"), "{err}");
        assert_eq!(el.text, "éçb");
        assert!(el.runs.is_empty());
        assert_eq!((el.weight, el.italic), (template.weight, template.italic));
        // Runs that do not fit the template text are not mapped at all.
        let mut el = template.clone();
        el.runs[0].len = 99;
        assert!(carry_runs(&mut el, &[piece(0..2, 0..2, true)], "é".into()).is_err());
        assert_eq!(el.text, "é");
        assert!(el.runs.is_empty());
        // Whole-text style moves into the element only when the result is kept.
        let mut el = template.clone();
        carry_runs(&mut el, &[piece(0..2, 0..2, true)], "é".into()).unwrap();
        assert_eq!((el.text.as_str(), el.weight), ("é", 700));
        assert!(el.runs.is_empty());
        // Literal text that resolves to itself is not touched, canonical or not.
        let mut el = styled(
            "ab",
            serde_json::json!([{"start": 0, "len": 2, "weight": 700}]),
        );
        let before = el.clone();
        carry_runs(&mut el, &[piece(0..2, 0..2, true)], "ab".into()).unwrap();
        assert_eq!(el, before);
    }

    #[test]
    fn user_dates_accept_local_datetimes_without_an_offset() {
        let ctx = RenderContext::fixed();
        let dt = parse_user_date("2024-01-01T12:30:00", &ctx).unwrap();
        assert_eq!((dt.year(), dt.month() as u8, dt.day()), (2024, 1, 1));
        assert_eq!((dt.hour(), dt.minute(), dt.second()), (12, 30, 0));
        // XLSX date-times with milliseconds are accepted too.
        let dt = parse_user_date("2024-01-01T12:30:00.500", &ctx).unwrap();
        assert_eq!(dt.millisecond(), 500);
        // Date-only values keep working.
        assert_eq!(parse_user_date("2024-01-01", &ctx).unwrap().hour(), 0);
    }

    #[test]
    fn json_numbers_keep_their_written_digits() {
        // 9.99 as a binary float is 9.9900000000000002...; the label must say 9.99.
        for (text, expected) in [
            ("9.99", "9.99"),
            ("0.1", "0.1"),
            ("1234.5", "1234.5"),
            ("12", "12"),
        ] {
            let v: serde_json::Value = serde_json::from_str(text).unwrap();
            assert_eq!(json_number(&v).unwrap().to_string(), expected, "{text}");
        }
        let big: serde_json::Value = serde_json::from_str("1e21").unwrap();
        assert!(json_number(&big).is_some());
    }

    #[test]
    fn pad_counter_variants() {
        assert_eq!(pad_counter(42, 0), "42");
        assert_eq!(pad_counter(42, 6), "000042");
        assert_eq!(pad_counter(1234567, 3), "1234567");
        assert_eq!(pad_counter(-42, 6), "-00042");
        assert_eq!(pad_counter(0, 4), "0000");
    }

    #[test]
    fn asset_hash_validation() {
        assert!(is_asset_hash(
            "sha256:9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
        ));
        assert!(!is_asset_hash("sha256:xyz"));
        assert!(!is_asset_hash(
            "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08"
        ));
        assert!(!is_asset_hash("sha256:9f86"));
    }

    #[test]
    fn json_number_kinds() {
        assert_eq!(json_number(&serde_json::json!(5)), Some(Decimal::from(5)));
        assert_eq!(
            json_number(&serde_json::json!(5.25)),
            Some(Decimal::new(525, 2))
        );
        assert_eq!(json_number(&serde_json::json!("5")), None);
    }
}
