//! The template engine: a parse cache plus `check`, `resolve` and `form`.

use std::collections::HashMap;
use std::collections::HashSet;
use std::hash::DefaultHasher;
use std::hash::Hash;
use std::hash::Hasher;
use std::sync::Arc;
use std::sync::Mutex;

use reyin_model::ids::DocumentId;
use reyin_model::label::{Element, LabelDocument, VariableKind};

use crate::context::RenderContext;
use crate::error::TemplateError;
use crate::expr::{self, Arg, Node, Seg};
use crate::form::{self, FormSchema};
use crate::issue::{Severity, TemplateIssue};
use crate::resolve::{self, CachedField, FieldSpec, ResolveOutcome, ResolveState};

/// The parse cache: document id + content hash → parsed expression fields.
type Cache = HashMap<(DocumentId, u64), Arc<HashMap<String, CachedField>>>;

/// Checks templates, merges data records and builds UI forms.
///
/// Parsed expressions are cached per document (keyed by document id and a content
/// hash), so checking and resolving the same template repeatedly is cheap. The cache
/// is a pure optimization: parsing is deterministic, so a stale entry can only ever
/// return the same result a fresh parse would.
#[derive(Default)]
pub struct Engine {
    cache: Mutex<Cache>,
}

impl Engine {
    /// A new engine with an empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn parsed(&self, tpl: &LabelDocument) -> Arc<HashMap<String, CachedField>> {
        let key = cache_key(tpl);
        if let Some(hit) = self.lock().get(&key) {
            return hit.clone();
        }
        let mut map = HashMap::new();
        resolve::collect_fields(tpl, |visit| {
            let field = match visit.spec {
                FieldSpec::Template => CachedField::Text(expr::parse_template(&visit.text)),
                FieldSpec::PrintIf => CachedField::PrintIf(expr::parse_print_if(&visit.text)),
            };
            map.insert(visit.path, field);
        });
        let arc = Arc::new(map);
        let mut cache = self.lock();
        // Bound retained documents in long-lived daemon processes. Active callers
        // keep their Arc even when the cache is cleared.
        if cache.len() >= 64 {
            cache.clear();
        }
        cache.insert(key, arc.clone());
        arc
    }

    /// Check a template without any data: syntax, unknown variables and functions,
    /// declaration problems (bad patterns, rules, defaults), and the structural rules
    /// from `LabelDocument::validate`. Issues are sorted by path for determinism.
    pub fn check(&self, tpl: &LabelDocument) -> Vec<TemplateIssue> {
        let mut issues = Vec::new();
        for msg in tpl.validate() {
            issues.push(TemplateIssue::error("document", msg));
        }
        let parsed = self.parsed(tpl);
        let keys: HashSet<&str> = tpl.variables.iter().map(|v| v.key.as_str()).collect();
        for (path, field) in parsed.iter() {
            match field {
                CachedField::Text(Err(e)) => {
                    issues.push(TemplateIssue::error(path, e.to_string()));
                }
                CachedField::PrintIf(Err(e)) => {
                    issues.push(TemplateIssue::error(path, format!("print_if: {e}")));
                }
                CachedField::Text(Ok(t)) => check_template(t, &keys, path, &mut issues),
                CachedField::PrintIf(Ok(n)) => check_node(n, &keys, path, &mut issues),
            }
        }
        for decl in &tpl.variables {
            check_decl(decl, &mut issues);
        }
        check_elements(&tpl.elements, &mut issues);
        check_run_boundaries(&tpl.elements, &parsed, &mut issues);
        issues.sort_by(|a, b| a.path.cmp(&b.path).then(a.message.cmp(&b.message)));
        issues
    }

    /// Merge `records` into labels: one [`crate::ResolvedLabel`] per record.
    ///
    /// Fails on the first record error; earlier labels are discarded. Counter values
    /// consumed are returned in [`ResolveOutcome::counters_used`] for journaling.
    /// `ctx.now` is pinned by the caller per job so reprints are identical.
    pub fn resolve(
        &self,
        tpl: &LabelDocument,
        records: &[crate::Record],
        ctx: &mut RenderContext,
    ) -> Result<ResolveOutcome, TemplateError> {
        let structural = tpl.validate();
        if !structural.is_empty() {
            return Err(TemplateError::InvalidDocument(structural.join("; ")));
        }
        resolve::scan_raw_elements(&tpl.elements, ctx.untrusted_values)?;
        let parsed = self.parsed(tpl);
        let mut state = ResolveState::new(ctx, &parsed);
        let mut labels = Vec::with_capacity(records.len());
        let mut any_secret = false;
        for (i, record) in records.iter().enumerate() {
            state.begin_label();
            let (label, rec_secret) = resolve_record(&mut state, tpl, record, i)?;
            any_secret |= rec_secret;
            labels.push(label);
        }
        let counters_used = state.counters_used()?;
        let counters_next = state.counters_next()?;
        tracing::debug!(
            template = %tpl.id,
            records = records.len(),
            "resolved template"
        );
        Ok(ResolveOutcome {
            labels,
            counters_used,
            counters_next,
            contains_secrets: any_secret,
        })
    }

    /// Merge records, returning one outcome per record instead of failing the
    /// whole batch at the first bad row.
    ///
    /// Structural template problems (invalid document) still fail: nothing can be
    /// resolved. A per-record error (missing required value, expression error,
    /// output limit) is stored in that record's RecordOutcome, so a caller can
    /// print the other labels and report the failing input rows. Counter values
    /// are job-wide and reflect every processed record; contains_secrets is true
    /// when any successful label has one.
    pub fn resolve_records(
        &self,
        tpl: &LabelDocument,
        records: &[crate::Record],
        ctx: &mut RenderContext,
    ) -> Result<crate::RecordsOutcome, TemplateError> {
        let structural = tpl.validate();
        if !structural.is_empty() {
            return Err(TemplateError::InvalidDocument(structural.join("; ")));
        }
        resolve::scan_raw_elements(&tpl.elements, ctx.untrusted_values)?;
        // Template-level problems (expression syntax, unknown variables) are
        // structural: every record would fail the same way, so fail the batch
        // instead of returning N identical record errors.
        let issues = self.check(tpl);
        let errors: Vec<String> = issues
            .iter()
            .filter(|issue| issue.severity == Severity::Error)
            .map(|issue| format!("{}: {}", issue.path, issue.message))
            .collect();
        if !errors.is_empty() {
            return Err(TemplateError::InvalidDocument(errors.join("; ")));
        }
        let parsed = self.parsed(tpl);
        let mut state = ResolveState::new(ctx, &parsed);
        let mut outcomes = Vec::with_capacity(records.len());
        let mut any_secret = false;
        for (index, record) in records.iter().enumerate() {
            state.begin_label();
            let counters = state.counter_snapshot();
            match resolve_record(&mut state, tpl, record, index) {
                Ok((label, secret)) => {
                    any_secret |= secret;
                    outcomes.push(crate::RecordOutcome {
                        index,
                        result: Ok(label),
                    });
                }
                Err(error) => {
                    // A failed record must not burn counters or keep its output
                    // budget; the next record starts from the snapshot.
                    state.restore_counters(counters);
                    outcomes.push(crate::RecordOutcome {
                        index,
                        result: Err(error),
                    });
                }
            }
        }
        let counters_used = state.counters_used()?;
        let counters_next = state.counters_next()?;
        tracing::debug!(
            template = %tpl.id,
            records = records.len(),
            failed = outcomes.iter().filter(|outcome| outcome.result.is_err()).count(),
            "resolved records"
        );
        Ok(crate::RecordsOutcome {
            outcomes,
            counters_used,
            counters_next,
            contains_secrets: any_secret,
        })
    }

    /// Build a form schema (for UIs) from the template's variable declarations.
    pub fn form(&self, tpl: &LabelDocument) -> FormSchema {
        form::form_for(&tpl.variables)
    }
}

/// Resolve one record into a label, preserving job-wide counter state.
fn resolve_record(
    state: &mut ResolveState<'_>,
    tpl: &LabelDocument,
    record: &crate::Record,
    index: usize,
) -> Result<(crate::ResolvedLabel, bool), TemplateError> {
    let (env, secret) = resolve::build_env(&tpl.variables, record, index, state)?;
    let elements = resolve::resolve_elements(state, &tpl.elements, &env, index + 1)?;
    let mut document = tpl.clone();
    document.elements = elements;
    Ok((
        crate::ResolvedLabel {
            document,
            contains_secrets: secret,
        },
        secret,
    ))
}

fn cache_key(tpl: &LabelDocument) -> (DocumentId, u64) {
    let mut hasher = DefaultHasher::new();
    match serde_json::to_vec(tpl) {
        Ok(bytes) => hasher.write(&bytes),
        // LabelDocument serialization does not fail in practice; fall back to the id
        // so the cache still distinguishes documents.
        Err(_) => tpl.id.hash(&mut hasher),
    }
    (tpl.id, hasher.finish())
}

fn check_template(
    tpl: &expr::Template,
    keys: &HashSet<&str>,
    path: &str,
    issues: &mut Vec<TemplateIssue>,
) {
    for seg in &tpl.segs {
        match seg {
            Seg::Text(_) => {}
            Seg::Expr(node) => check_node(node, keys, path, issues),
            Seg::Block { cond, body, .. } => {
                check_node(cond, keys, path, issues);
                check_template(body, keys, path, issues);
            }
        }
    }
}

fn check_node(node: &Node, keys: &HashSet<&str>, path: &str, issues: &mut Vec<TemplateIssue>) {
    match node {
        Node::Var(name) => {
            if !keys.contains(name.as_str()) {
                issues.push(TemplateIssue::error(
                    path,
                    format!("unknown variable `{name}`"),
                ));
            }
        }
        Node::Call { func, args } => {
            for arg in args {
                if let Arg::Var(name) = arg
                    && !keys.contains(name.as_str())
                {
                    issues.push(TemplateIssue::error(
                        path,
                        format!("unknown variable `{name}`"),
                    ));
                }
            }
            let Some((min, max)) = expr::arity(func) else {
                issues.push(TemplateIssue::error(
                    path,
                    format!("unknown function `{func}`"),
                ));
                return;
            };
            if args.len() < min || args.len() > max {
                issues.push(TemplateIssue::error(
                    path,
                    format!(
                        "`{func}` expects {min}..{max} arguments, got {}",
                        args.len()
                    ),
                ));
                return;
            }
            check_literals(func, args, path, issues);
        }
    }
}

/// Checks that apply when an argument is a literal (record-time values are validated
/// during evaluation instead).
fn check_literals(func: &str, args: &[Arg], path: &str, issues: &mut Vec<TemplateIssue>) {
    let bad = |msg: String| TemplateIssue::error(path, msg);
    match (func, args) {
        ("pad", [_, Arg::Num(width), Arg::Str(fill)]) => {
            if *width < 0.into() {
                issues.push(bad("`pad` width must not be negative".into()));
            } else if expr::to_bounded_usize(width, expr::MAX_PAD_WIDTH).is_none() {
                issues.push(bad(format!("`pad` width exceeds {}", expr::MAX_PAD_WIDTH)));
            }
            if fill.is_empty() {
                issues.push(bad("`pad` fill must not be empty".into()));
            }
        }
        ("truncate", [_, Arg::Num(n)]) => {
            if *n < 0.into() {
                issues.push(bad("`truncate` length must not be negative".into()));
            }
        }
        ("date", [_, Arg::Str(pattern)]) => {
            if let Err(e) = expr::check_date_pattern(pattern) {
                issues.push(bad(format!("`date` pattern: {e}")));
            }
        }
        ("number", [_, Arg::Str(pattern)]) => {
            if let Err(e) = expr::check_number_pattern(pattern) {
                issues.push(bad(format!("`number` pattern: {e}")));
            }
        }
        _ => {}
    }
}

fn check_decl(decl: &reyin_model::label::VariableDecl, issues: &mut Vec<TemplateIssue>) {
    let key = format!("variables.{}", decl.key);
    match &decl.kind {
        VariableKind::Number { pattern: Some(p) } => {
            if let Err(e) = expr::check_number_pattern(p) {
                issues.push(TemplateIssue::error(&key, format!("number pattern: {e}")));
            }
        }
        VariableKind::Date { rule: Some(rule) } => {
            let probe = RenderContext::fixed();
            if let Err(e) = expr::eval_date_rule(rule, probe.now, probe.timezone) {
                issues.push(TemplateIssue::error(&key, format!("date rule: {e}")));
            }
        }
        VariableKind::Choice { options } => {
            if let Some(serde_json::Value::String(s)) = &decl.default
                && !options.contains(s)
            {
                issues.push(TemplateIssue::error(
                    &key,
                    "default is not one of the declared options",
                ));
            }
        }
        VariableKind::Counter { step, .. } => {
            if *step == 0 {
                issues.push(TemplateIssue::warning(
                    &key,
                    "counter step is 0: every record gets the same value",
                ));
            }
        }
        VariableKind::Qr => {
            if let Some(v) = &decl.default {
                let result: Result<reyin_qr::Payload, _> = serde_json::from_value(v.clone());
                match result {
                    Ok(payload) => {
                        for issue in payload.validate() {
                            let severity = match issue.severity {
                                reyin_qr::Severity::Error => Severity::Error,
                                reyin_qr::Severity::Warning => Severity::Warning,
                            };
                            issues.push(TemplateIssue {
                                path: key.clone(),
                                severity,
                                message: format!("qr default {}: {}", issue.field, issue.message),
                            });
                        }
                    }
                    Err(_) => issues.push(TemplateIssue::error(
                        &key,
                        "qr default is not a valid QR payload structure",
                    )),
                }
            }
        }
        _ => {}
    }
}

fn check_elements(els: &[Element], issues: &mut Vec<TemplateIssue>) {
    for el in els {
        if let Element::Date(e) = el {
            if let Some(name) = &e.timezone
                && RenderContext::timezone(name).is_none()
            {
                issues.push(TemplateIssue::error(
                    &e.common.id,
                    format!("unknown time zone `{name}`"),
                ));
            }
            if let Err(err) = expr::check_date_pattern(&e.format) {
                issues.push(TemplateIssue::error(
                    format!("{}.format", e.common.id),
                    format!("date format: {err}"),
                ));
            }
            if let Some(offset) = &e.offset {
                let probe = RenderContext::fixed();
                let tz = e
                    .timezone
                    .as_deref()
                    .and_then(RenderContext::timezone)
                    .unwrap_or(probe.timezone);
                if let Err(err) = expr::apply_offset(probe.now, tz, offset) {
                    issues.push(TemplateIssue::error(
                        format!("{}.offset", e.common.id),
                        format!("date offset: {err}"),
                    ));
                }
            }
        }
        if let Element::RawPassthrough(e) = el
            && e.data.contains("{{")
        {
            issues.push(TemplateIssue::error(
                &e.common.id,
                "raw printer-command elements cannot contain template variables or `{{` placeholders",
            ));
        }
        if let Element::Group(g) = el {
            check_elements(&g.children, issues);
        }
    }
}

/// Warn about each text element whose partial formatting starts or ends inside a
/// `{{…}}` tag, in groups too. Such a label still resolves: a placeholder's value is
/// formatted as a whole, and a block tag prints nothing.
fn check_run_boundaries(
    elements: &[Element],
    parsed: &HashMap<String, CachedField>,
    issues: &mut Vec<TemplateIssue>,
) {
    for el in elements {
        match el {
            Element::Text(e) => {
                // A text that does not parse already has its own error.
                if let Some(CachedField::Text(Ok(tpl))) =
                    parsed.get(&resolve::field_root(&e.common.id))
                    && resolve::run_boundary_inside_tag(e, tpl)
                {
                    issues.push(TemplateIssue::warning(
                        format!("{}.runs", e.common.id),
                        "partial formatting starts or ends inside a `{{…}}` tag: a placeholder's whole value takes the first formatting that touches it; a block tag prints nothing",
                    ));
                }
            }
            Element::Group(g) => check_run_boundaries(&g.children, parsed, issues),
            _ => {}
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use reyin_model::label::{Element, TextElement};
    use reyin_model::units::Um;

    fn text_el(id: &str, text: &str) -> Element {
        Element::Text(TextElement {
            common: reyin_model::label::ElementCommon {
                id: id.to_string(),
                frame: reyin_model::geometry::Rect {
                    x: Um(0),
                    y: Um(0),
                    w: Um(1000),
                    h: Um(1000),
                },
                rotation: Default::default(),
                locked: false,
                hidden: false,
                print_if: None,
            },
            text: text.to_string(),
            font: None,
            size_pt: 10.0,
            weight: 400,
            italic: false,
            underline: false,
            strikethrough: false,
            align: Default::default(),
            valign: Default::default(),
            line_spacing: 1.0,
            fit: Default::default(),
            invert: false,
            runs: Vec::new(),
        })
    }

    fn tpl_with(vars: Vec<reyin_model::label::VariableDecl>, els: Vec<Element>) -> LabelDocument {
        let base = crate::builtin::test_template();
        LabelDocument {
            variables: vars,
            elements: els,
            ..base
        }
    }

    #[test]
    fn check_flags_unknown_variable() {
        let tpl = tpl_with(vec![], vec![text_el("t", "Hi {{name}}")]);
        let issues = Engine::new().check(&tpl);
        assert!(
            issues
                .iter()
                .any(|i| i.message.contains("unknown variable `name`")),
            "{issues:?}"
        );
    }

    #[test]
    fn check_flags_unknown_function() {
        let tpl = tpl_with(vec![], vec![text_el("t", "{{frobnicate x}}")]);
        let issues = Engine::new().check(&tpl);
        assert!(
            issues
                .iter()
                .any(|i| i.message.contains("unknown function `frobnicate`")),
            "{issues:?}"
        );
    }

    #[test]
    fn check_ok_template_is_clean() {
        let tpl = tpl_with(
            vec![reyin_model::label::VariableDecl {
                key: "name".into(),
                kind: VariableKind::Text { max_len: Some(10) },
                label: "Name".into(),
                required: false,
                default: None,
            }],
            vec![text_el("t", "Hi {{upper name}}")],
        );
        assert_eq!(Engine::new().check(&tpl), Vec::new());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod cache_bound_tests {
    use super::*;

    #[test]
    fn retained_document_cache_is_bounded() {
        let engine = Engine::new();
        let mut tpl: LabelDocument =
            serde_json::from_str(include_str!("../templates/samples/hello.json")).unwrap();
        for i in 0..130 {
            tpl.elements.clear();
            tpl.name = format!("template {i}");
            engine.parsed(&tpl);
            assert!(engine.lock().len() <= 64);
        }
    }
}
