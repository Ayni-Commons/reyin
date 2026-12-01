//! The validator: cross references and the safety rules of the file format
//! (sections 3 and 4, checks 7 and 8 of section 6.1).
//!
//! It is pure and works on a parsed [`FlowDef`]. Issues carry fixed messages and
//! pointers made safe by [`Ptr`]; nothing from the file is repeated.
//!
//! Executor parameter validation (`param_*` codes) belongs to the executors and arrives
//! with them; the shape rules of section 4 are checked here.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::canonical::write_value;
use crate::error::{FlowIssue, IssueCode, Sink};
use crate::ids::{Alias, VarName, is_ident};
use crate::limits as lim;
use crate::model::{ActionKind, Condition, FlowDef, Operand, Scalar, StepDef, TriggerSpec};
use crate::parse::{Obj, get_alias, get_arr, get_int, get_path, get_str};
use crate::path::{Path, Root};
use crate::placeholder::{self, PlaceholderError};
use crate::pointer::Ptr;
use crate::secrets;
use crate::trace::{Origin, Tracer};

#[derive(Default)]
struct Used {
    connections: BTreeSet<String>,
    printers: BTreeSet<String>,
    templates: BTreeSet<String>,
}

struct Declared {
    connections: BTreeSet<String>,
    printers: BTreeSet<String>,
    templates: BTreeSet<String>,
}

struct StepCtx<'a> {
    earlier: BTreeSet<&'a str>,
    declared: &'a Declared,
    tracer: &'a Tracer,
}

/// Validates a parsed definition and returns every issue found (errors and warnings),
/// at most [`lim::MAX_ISSUES`].
#[must_use]
pub fn validate(def: &FlowDef) -> Vec<FlowIssue> {
    let mut sink = Sink::default();
    let mut used = Used::default();
    let root = Ptr::root();

    let declared = declared(def, &mut sink);
    check_text(def, &mut sink);

    // Variable names are unique across `vars` and manual inputs.
    let mut names: BTreeSet<&VarName> = BTreeSet::new();
    let inputs = match &def.trigger {
        TriggerSpec::Manual { inputs } => inputs.as_deref().unwrap_or(&[]),
        _ => &[],
    };
    for (list, base) in [
        (def.vars.as_deref().unwrap_or(&[]), root.child("vars")),
        (inputs, root.child("trigger").child("inputs")),
    ] {
        for (i, d) in list.iter().enumerate() {
            if !names.insert(&d.name) {
                sink.add(IssueCode::DuplicateId, &base.index(i).child("name"));
            }
        }
    }

    let prints = def.steps.iter().any(|s| s.action.kind.prints());
    check_trigger(def, prints, &declared, &mut used, &mut sink);

    if let Some(h) = &def.history {
        for (key, list) in [("keep", &h.keep), ("redact", &h.redact)] {
            for (i, p) in list.iter().flatten().enumerate() {
                if !p.is_trigger_payload() {
                    sink.add(
                        IssueCode::BadPath,
                        &root.child("history").child(key).index(i),
                    );
                }
            }
        }
    }

    let mut ids: BTreeSet<&str> = BTreeSet::new();
    let mut tracer = Tracer::new(def);
    for (i, st) in def.steps.iter().enumerate() {
        let sp = root.child("steps").index(i);
        if !ids.insert(st.id.as_str()) {
            sink.add(IssueCode::DuplicateId, &sp.child("id"));
        }
        let earlier: BTreeSet<&str> = def.steps[..i].iter().map(|s| s.id.as_str()).collect();
        let sc = StepCtx {
            earlier,
            declared: &declared,
            tracer: &tracer,
        };
        if let Some(n) = &st.name
            && secrets::strict_secret_shape(n)
        {
            sink.add(IssueCode::LiteralSecret, &sp.child("name"));
        }
        if let Some(c) = &st.when {
            check_condition(c, &sp.child("when"), &sc, &mut sink);
        }
        check_params(st, &sp.child("params"), &sc, &mut used, &mut sink);
        if (st.idempotent == Some(true) && !can_be_idempotent(st))
            || (st.idempotent == Some(false) && st.action.kind.prints())
        {
            sink.add(IssueCode::IdempotentUnsupported, &sp.child("idempotent"));
        }
        tracer.apply(st);
    }

    if let Some(r) = &def.requires {
        let base = root.child("requires");
        for (i, c) in r.connections.iter().flatten().enumerate() {
            if !used.connections.contains(c.alias.as_str()) {
                sink.add(IssueCode::UnusedAlias, &base.child("connections").index(i));
            }
        }
        for (i, a) in r.printers.iter().flatten().enumerate() {
            if !used.printers.contains(a.as_str()) {
                sink.add(IssueCode::UnusedAlias, &base.child("printers").index(i));
            }
        }
        for (i, a) in r.templates.iter().flatten().enumerate() {
            if !used.templates.contains(a.as_str()) {
                sink.add(IssueCode::UnusedAlias, &base.child("templates").index(i));
            }
        }
    }
    if prints
        && def
            .limits
            .as_ref()
            .and_then(|l| l.max_prints_per_run)
            .is_none()
    {
        sink.add(IssueCode::NoPrintCap, &root.child("limits"));
    }
    sink.issues
}

fn declared(def: &FlowDef, sink: &mut Sink) -> Declared {
    let base = Ptr::root().child("requires");
    let mut d = Declared {
        connections: BTreeSet::new(),
        printers: BTreeSet::new(),
        templates: BTreeSet::new(),
    };
    if let Some(r) = &def.requires {
        for (i, c) in r.connections.iter().flatten().enumerate() {
            if !d.connections.insert(c.alias.as_str().to_owned()) {
                sink.add(
                    IssueCode::DuplicateId,
                    &base.child("connections").index(i).child("alias"),
                );
            }
        }
        for (i, a) in r.printers.iter().flatten().enumerate() {
            if !d.printers.insert(a.as_str().to_owned()) {
                sink.add(
                    IssueCode::DuplicateId,
                    &base.child("printers").index(i).child("alias"),
                );
            }
        }
        for (i, a) in r.templates.iter().flatten().enumerate() {
            if !d.templates.insert(a.as_str().to_owned()) {
                sink.add(
                    IssueCode::DuplicateId,
                    &base.child("templates").index(i).child("alias"),
                );
            }
        }
    }
    d
}

/// Credential shapes in the free text of the file (name, description, notes, defaults).
fn check_text(def: &FlowDef, sink: &mut Sink) {
    let root = Ptr::root();
    let mut flag = |s: &str, p: Ptr| {
        if secrets::strict_secret_shape(s) {
            sink.add(IssueCode::LiteralSecret, &p);
        }
    };
    flag(&def.name, root.child("name"));
    if let Some(d) = &def.description {
        flag(d, root.child("description"));
    }
    for (k, v) in def.meta.iter().flatten() {
        flag(v, root.child("meta").child(k));
    }
    let defaults = def.vars.iter().flatten().enumerate();
    for (i, d) in defaults {
        if let Some(Scalar::Str(s)) = &d.default {
            flag(s, root.child("vars").index(i).child("default"));
        }
    }
    if let TriggerSpec::Webhook { topic, .. } = &def.trigger {
        flag(topic, root.child("trigger").child("topic"));
    }
}

fn check_trigger(
    def: &FlowDef,
    prints: bool,
    declared: &Declared,
    used: &mut Used,
    sink: &mut Sink,
) {
    let tp = Ptr::root().child("trigger");
    let (connection, business_key, version_key) = match &def.trigger {
        TriggerSpec::Webhook {
            connection,
            business_key,
            version_key,
            ..
        }
        | TriggerSpec::Poll {
            connection,
            business_key,
            version_key,
            ..
        } => (connection, business_key, version_key),
        _ => return,
    };
    if declared.connections.contains(connection.as_str()) {
        used.connections.insert(connection.as_str().to_owned());
    } else {
        sink.add(IssueCode::UndeclaredAlias, &tp.child("connection"));
    }
    for (key, p) in [("business_key", business_key), ("version_key", version_key)] {
        if let Some(p) = p
            && !p.has_payload_field()
        {
            sink.add(IssueCode::BadPath, &tp.child(key));
        }
    }
    if prints && business_key.is_none() {
        sink.add(IssueCode::MissingBusinessKey, &tp);
    }
}

fn can_be_idempotent(st: &StepDef) -> bool {
    match st.action.kind {
        ActionKind::PrintLabel | ActionKind::RunBatch | ActionKind::SetVariable => true,
        ActionKind::Notify => false,
        ActionKind::HttpRequest => {
            let p = &st.action.params;
            let safe_method = p
                .get("method")
                .and_then(Value::as_str)
                .is_some_and(|m| matches!(m, "GET" | "PUT" | "DELETE"));
            safe_method || p.get("idempotency_key").and_then(Value::as_bool) == Some(true)
        }
    }
}

// ---- paths, conditions, placeholders ----

/// Event metadata a flow may read besides `trigger.payload`.
const TRIGGER_METADATA: [&str; 3] = ["source", "topic", "received_at"];
/// Facts about the run a flow may read.
const RUN_FACTS: [&str; 4] = ["id", "flow", "started_at", "mode"];

fn one_of(p: &Path, names: &[&str]) -> bool {
    matches!(p.segments(), [s] if names.contains(&s.as_str()))
}

fn check_path_ref(p: &Path, ptr: &Ptr, allow_item: bool, sc: &StepCtx<'_>, sink: &mut Sink) {
    match p.root() {
        Root::Item | Root::Index if !allow_item => sink.add(IssueCode::ItemOutsideLoop, ptr),
        // Readable metadata is exactly what the format lists; nothing else.
        Root::Trigger if !p.is_trigger_payload() && !one_of(p, &TRIGGER_METADATA) => {
            sink.add(IssueCode::BadPath, ptr);
        }
        Root::Run if !one_of(p, &RUN_FACTS) => sink.add(IssueCode::BadPath, ptr),
        Root::Steps => {
            let known = p
                .segments()
                .first()
                .is_some_and(|id| sc.earlier.contains(id.as_str()));
            if !known {
                sink.add(IssueCode::ForwardReference, ptr);
            }
        }
        _ => {}
    }
}

fn check_template_string(s: &str, ptr: &Ptr, allow_item: bool, sc: &StepCtx<'_>, sink: &mut Sink) {
    match placeholder::scan(s) {
        Err(PlaceholderError::Bad) => sink.add(IssueCode::BadPlaceholder, ptr),
        Err(PlaceholderError::BadPath) => sink.add(IssueCode::BadPath, ptr),
        Ok(list) => {
            for ph in list {
                check_path_ref(&ph.path, ptr, allow_item, sc, sink);
            }
        }
    }
}

fn check_condition(c: &Condition, ptr: &Ptr, sc: &StepCtx<'_>, sink: &mut Sink) {
    match c {
        Condition::All(l) | Condition::Any(l) => {
            let key = if matches!(c, Condition::All(_)) {
                "all"
            } else {
                "any"
            };
            for (i, x) in l.iter().enumerate() {
                check_condition(x, &ptr.child(key).index(i), sc, sink);
            }
        }
        Condition::Not(x) => check_condition(x, &ptr.child("not"), sc, sink),
        Condition::Exists(p) => check_path_ref(p, &ptr.child("exists"), false, sc, sink),
        Condition::Cmp { path, value, .. } => {
            check_path_ref(path, &ptr.child("path"), false, sc, sink);
            let strings: Vec<&str> = match value {
                Operand::One(Scalar::Str(s)) => vec![s],
                Operand::List(l) => l
                    .iter()
                    .filter_map(|x| {
                        if let Scalar::Str(s) = x {
                            Some(s.as_str())
                        } else {
                            None
                        }
                    })
                    .collect(),
                _ => Vec::new(),
            };
            if strings.iter().any(|s| secrets::strict_secret_shape(s)) {
                sink.add(IssueCode::LiteralSecret, &ptr.child("value"));
            }
        }
    }
}

// ---- params ----

/// Secret objects, credential shapes and sizes anywhere in `params`.
fn prewalk(v: &Value, ptr: &Ptr, depth: usize, sink: &mut Sink) {
    if depth > lim::MAX_DEPTH {
        sink.add(IssueCode::TooDeep, ptr);
        return;
    }
    match v {
        Value::String(s) => {
            if s.len() > lim::MAX_PARAM_STRING_BYTES {
                sink.add(IssueCode::OutOfRange, ptr);
            } else if secrets::strict_secret_shape(s) {
                sink.add(IssueCode::LiteralSecret, ptr);
            }
        }
        Value::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                prewalk(x, &ptr.index(i), depth + 1, sink);
            }
        }
        Value::Object(m) => {
            if m.keys().any(|k| k.eq_ignore_ascii_case("secret")) {
                sink.add(IssueCode::SecretInTemplate, ptr);
            }
            for (k, x) in m {
                let kp = ptr.child(k);
                if secrets::strict_secret_shape(k) {
                    sink.add(IssueCode::LiteralSecret, &kp);
                }
                prewalk(x, &kp, depth + 1, sink);
            }
        }
        _ => {}
    }
}

/// Free-form value (body, `set_variable.value`, mapping): placeholders in its strings.
/// Below a credential-named key, at any depth, every string must be empty or a bare
/// placeholder that reads no text written in the file, and no number or boolean is
/// allowed. Object keys may not hold placeholders (keys are never expanded).
fn free_value(
    v: &Value,
    ptr: &Ptr,
    allow_item: bool,
    sc: &StepCtx<'_>,
    sink: &mut Sink,
    depth: usize,
) {
    free_value_in(v, ptr, allow_item, sc, sink, depth, false);
}

fn free_value_in(
    v: &Value,
    ptr: &Ptr,
    allow_item: bool,
    sc: &StepCtx<'_>,
    sink: &mut Sink,
    depth: usize,
    cred: bool,
) {
    if depth > lim::MAX_DEPTH {
        return;
    }
    match v {
        Value::String(s) => {
            check_template_string(s, ptr, allow_item, sc, sink);
            if cred && !credential_value_ok(s, sc) {
                sink.add(IssueCode::LiteralSecret, ptr);
            }
        }
        Value::Number(_) | Value::Bool(_) if cred => sink.add(IssueCode::LiteralSecret, ptr),
        Value::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                free_value_in(x, &ptr.index(i), allow_item, sc, sink, depth + 1, cred);
            }
        }
        Value::Object(m) => {
            for (k, x) in m {
                let kp = ptr.child(k);
                if k.contains("{{") {
                    sink.add(IssueCode::BadValue, &kp);
                }
                let c = cred || secrets::credential_name(k);
                free_value_in(x, &kp, allow_item, sc, sink, depth + 1, c);
            }
        }
        _ => {}
    }
}

fn check_params(st: &StepDef, ptr: &Ptr, sc: &StepCtx<'_>, used: &mut Used, sink: &mut Sink) {
    let params = &st.action.params;
    let mut buf = Vec::new();
    write_value(params, &mut buf);
    if buf.len() > lim::MAX_PARAMS_BYTES {
        sink.add(IssueCode::OutOfRange, ptr);
        return;
    }
    prewalk(params, ptr, 0, sink);
    let Some(mut o) = Obj::new(params, ptr, sink) else {
        return;
    };
    match st.action.kind {
        ActionKind::PrintLabel => print_label(&mut o, sc, used, sink),
        ActionKind::RunBatch => run_batch(&mut o, sc, used, sink),
        ActionKind::HttpRequest => http_request(&mut o, sc, used, sink),
        ActionKind::SetVariable => set_variable(&mut o, sc, sink),
        ActionKind::Notify => notify(&mut o, sc, used, sink),
    }
    o.finish(sink);
}

fn declared_alias(
    o: &mut Obj<'_>,
    key: &'static str,
    set: &BTreeSet<String>,
    used: &mut BTreeSet<String>,
    sink: &mut Sink,
) {
    if let Some((v, p)) = o.req(key, sink)
        && let Some(a) = get_alias(v, &p, sink)
    {
        if set.contains(a.as_str()) {
            used.insert(a.as_str().to_owned());
        } else {
            sink.add(IssueCode::UndeclaredAlias, &p);
        }
    }
}

fn print_label(o: &mut Obj<'_>, sc: &StepCtx<'_>, used: &mut Used, sink: &mut Sink) {
    declared_alias(
        o,
        "template",
        &sc.declared.templates,
        &mut used.templates,
        sink,
    );
    declared_alias(
        o,
        "printer",
        &sc.declared.printers,
        &mut used.printers,
        sink,
    );
    if let Some((v, p)) = o.req("data", sink) {
        data_map(v, &p, false, sc, sink);
    }
    if let Some((v, p)) = o.opt("copies") {
        get_int(v, &p, &lim::COPIES, sink);
    }
}

/// `data` of `print_label` (scalars) and `mapping` of `run_batch` (strings).
fn data_map(v: &Value, ptr: &Ptr, mapping: bool, sc: &StepCtx<'_>, sink: &mut Sink) {
    let Value::Object(m) = v else {
        sink.add(IssueCode::WrongType, ptr);
        return;
    };
    if m.len() > lim::MAX_DATA_KEYS || (mapping && m.is_empty()) {
        sink.add(IssueCode::OutOfRange, ptr);
    }
    for (k, x) in m {
        let kp = ptr.child(k);
        if !is_ident(k, lim::MAX_VAR_NAME) {
            sink.add(IssueCode::BadValue, &kp);
        }
        match x {
            Value::String(s) => check_template_string(s, &kp, mapping, sc, sink),
            Value::Number(_) | Value::Bool(_) | Value::Null if !mapping => {}
            _ => sink.add(IssueCode::WrongType, &kp),
        }
    }
}

fn run_batch(o: &mut Obj<'_>, sc: &StepCtx<'_>, used: &mut Used, sink: &mut Sink) {
    declared_alias(
        o,
        "template",
        &sc.declared.templates,
        &mut used.templates,
        sink,
    );
    declared_alias(
        o,
        "printer",
        &sc.declared.printers,
        &mut used.printers,
        sink,
    );
    if let Some((v, p)) = o.req("rows", sink)
        && let Some(path) = get_path(v, &p, sink)
    {
        check_path_ref(&path, &p, false, sc, sink);
    }
    if let Some((v, p)) = o.req("mapping", sink) {
        data_map(v, &p, true, sc, sink);
    }
    if let Some((v, p)) = o.opt("chunk") {
        get_int(v, &p, &lim::CHUNK, sink);
    }
}

fn header_or_key_ok(k: &str, extra: bool) -> bool {
    !k.is_empty()
        && k.len() <= 64
        && k.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || (extra && matches!(b, b'_' | b'.')))
}

fn http_request(o: &mut Obj<'_>, sc: &StepCtx<'_>, used: &mut Used, sink: &mut Sink) {
    declared_alias(
        o,
        "connection",
        &sc.declared.connections,
        &mut used.connections,
        sink,
    );
    if let Some((v, p)) = o.req("method", sink) {
        match get_str(v, &p, 0..=16, sink) {
            Some("GET" | "POST" | "PUT" | "PATCH" | "DELETE") | None => {}
            Some(_) => sink.add(IssueCode::BadValue, &p),
        }
    }
    if let Some((v, p)) = o.req("path", sink)
        && let Some(s) = get_str(v, &p, 0..=lim::MAX_PARAM_STRING_BYTES, sink)
    {
        request_path(s, &p, sc, sink);
    }
    if let Some((v, p)) = o.opt("query") {
        query(v, &p, sc, sink);
    }
    if let Some((v, p)) = o.opt("headers") {
        headers(v, &p, sink);
    }
    if let Some((v, p)) = o.opt("body") {
        if matches!(v, Value::Object(_) | Value::Array(_) | Value::String(_)) {
            free_value(v, &p, false, sc, sink, 0);
        } else {
            sink.add(IssueCode::WrongType, &p);
        }
    }
    if let Some((v, p)) = o.opt("expect_status")
        && let Some(items) = get_arr(v, &p, 1..=lim::MAX_EXPECT_STATUS, sink)
    {
        for (i, it) in items.iter().enumerate() {
            get_int(it, &p.index(i), &(100..=599), sink);
        }
    }
    if let Some((v, p)) = o.opt("idempotency_key") {
        crate::parse::get_bool(v, &p, sink);
    }
}

/// Text allowed in a request path (RFC 3986 path characters, ASCII, `%XX` escapes but
/// no double encoding). `allow_slash` is false for a placeholder default, which stands
/// for one segment.
pub(crate) fn path_text_ok(s: &str, allow_slash: bool) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let (Some(h), Some(l)) = (b.get(i + 1), b.get(i + 2)) else {
                    return false;
                };
                if !h.is_ascii_hexdigit() || !l.is_ascii_hexdigit() || (*h == b'2' && *l == b'5') {
                    return false;
                }
                i += 3;
                continue;
            }
            b'/' if allow_slash => {}
            c if c.is_ascii_alphanumeric() || b"-._~!$&'()*+,=:".contains(&c) => {}
            _ => return false,
        }
        i += 1;
    }
    true
}

fn request_path(s: &str, ptr: &Ptr, sc: &StepCtx<'_>, sink: &mut Sink) {
    let lit = match placeholder::literal_parts(s) {
        Ok(l) => l,
        Err(PlaceholderError::Bad) => return sink.add(IssueCode::BadPlaceholder, ptr),
        Err(PlaceholderError::BadPath) => return sink.add(IssueCode::BadPath, ptr),
    };
    check_template_string(s, ptr, false, sc, sink);
    let lower = lit.to_ascii_lowercase();
    // A default stands for a value: the path rules apply to it as to any value.
    let default_bad = placeholder::scan(s).unwrap_or_default().iter().any(|p| {
        p.default.as_ref().is_some_and(|d| {
            d == "." || d.contains("..") || d.contains('%') || !path_text_ok(d, false)
        })
    });
    if lit.contains("://") {
        sink.add(IssueCode::UrlNotAllowed, ptr);
    } else if !lit.starts_with('/') {
        sink.add(IssueCode::BadValue, ptr);
    } else if lit.starts_with("//")
        || lit.contains("..")
        || !path_text_ok(&lit, true)
        || ["%2e", "%2f", "%5c", "%00", "%23", "%3f", "%40"]
            .iter()
            .any(|e| lower.contains(e))
        || default_bad
    {
        sink.add(IssueCode::UrlNotAllowed, ptr);
    }
}

fn bare_placeholder(s: &str) -> bool {
    matches!(placeholder::scan(s), Ok(l) if l.len() == 1 && l[0].default.is_none())
        && placeholder::strip_placeholders(s).is_ok_and(|r| r.is_empty())
}

/// A credential-named key may only carry a bare placeholder that does not read text
/// written in the file (a literal, a default, a variable default).
fn credential_value_ok(s: &str, sc: &StepCtx<'_>) -> bool {
    s.is_empty() || (bare_placeholder(s) && !sc.tracer.of_str(s).contains(&Origin::Literal))
}

/// Literal text of a value (around placeholders and in their defaults) that looks like
/// an opaque credential.
fn literal_entropy(s: &str) -> bool {
    let Ok(rest) = placeholder::strip_placeholders(s) else {
        return false;
    };
    let defaults = placeholder::scan(s)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|p| p.default);
    std::iter::once(rest)
        .chain(defaults)
        .any(|t| secrets::high_entropy_token(&t))
}

fn query(v: &Value, ptr: &Ptr, sc: &StepCtx<'_>, sink: &mut Sink) {
    let Value::Object(m) = v else {
        sink.add(IssueCode::WrongType, ptr);
        return;
    };
    for (k, x) in m {
        let kp = ptr.child(k);
        if !header_or_key_ok(k, true) {
            sink.add(IssueCode::BadValue, &kp);
        }
        let credential = secrets::credential_name(k);
        match x {
            Value::String(s) => {
                check_template_string(s, &kp, false, sc, sink);
                if (credential && !credential_value_ok(s, sc)) || literal_entropy(s) {
                    sink.add(IssueCode::LiteralSecret, &kp);
                }
            }
            Value::Number(_) | Value::Bool(_) => {
                if credential {
                    sink.add(IssueCode::LiteralSecret, &kp);
                }
            }
            _ => sink.add(IssueCode::WrongType, &kp),
        }
    }
}

fn headers(v: &Value, ptr: &Ptr, sink: &mut Sink) {
    let Value::Object(m) = v else {
        sink.add(IssueCode::WrongType, ptr);
        return;
    };
    for (k, x) in m {
        let kp = ptr.child(k);
        if !header_or_key_ok(k, false) {
            sink.add(IssueCode::BadValue, &kp);
        }
        if secrets::forbidden_header(k) {
            sink.add(IssueCode::ForbiddenHeader, &kp);
        } else if secrets::credential_name(k) {
            sink.add(IssueCode::LiteralSecret, &kp);
        }
        match x {
            Value::String(s) => {
                if s.contains("{{") {
                    // Header values are literal: no payload data in a header.
                    sink.add(IssueCode::BadValue, &kp);
                } else if secrets::high_entropy_token(s) {
                    sink.add(IssueCode::LiteralSecret, &kp);
                }
            }
            // A secret form is reported by the pre-walk; any other object is a wrong type.
            Value::Object(m) if m.keys().any(|k| k.eq_ignore_ascii_case("secret")) => {}
            _ => sink.add(IssueCode::WrongType, &kp),
        }
    }
}

fn set_variable(o: &mut Obj<'_>, sc: &StepCtx<'_>, sink: &mut Sink) {
    if let Some((v, p)) = o.req("name", sink)
        && let Some(s) = get_str(v, &p, 0..=lim::MAX_VAR_NAME * 4, sink)
    {
        let reserved = ["trigger", "vars", "steps", "run", "item", "index"];
        if VarName::parse(s).is_none() || reserved.contains(&s) {
            sink.add(IssueCode::BadValue, &p);
        }
    }
    if let Some((v, p)) = o.req("value", sink) {
        free_value(v, &p, false, sc, sink, 0);
    }
}

fn notify(o: &mut Obj<'_>, sc: &StepCtx<'_>, used: &mut Used, sink: &mut Sink) {
    if let Some((v, p)) = o.req("connection", sink)
        && let Some(s) = get_str(v, &p, 0..=lim::MAX_STEP_ID * 4, sink)
        && s != "local"
    {
        match Alias::parse(s) {
            None => sink.add(IssueCode::BadValue, &p),
            Some(a) if sc.declared.connections.contains(a.as_str()) => {
                used.connections.insert(a.as_str().to_owned());
            }
            Some(_) => sink.add(IssueCode::UndeclaredAlias, &p),
        }
    }
    if let Some((v, p)) = o.req("message", sink)
        && let Some(s) = get_str(v, &p, 0..=lim::MAX_NOTIFY_CHARS, sink)
    {
        // The executor counts bytes: so does the file check.
        if s.len() > lim::MAX_NOTIFY_CHARS {
            sink.add(IssueCode::BadValue, &p);
        }
        check_template_string(s, &p, false, sc, sink);
    }
    if let Some((v, p)) = o.opt("level") {
        match get_str(v, &p, 0..=16, sink) {
            Some("info" | "warn" | "error") | None => {}
            Some(_) => sink.add(IssueCode::BadValue, &p),
        }
    }
}
