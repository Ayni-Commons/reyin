//! Checks against the host configuration (aliases, exportable fields, raw elements).
//!
//! A flow file names destinations, printers and templates only by alias. The host
//! tells this module which aliases exist; nothing here creates, edits or reads a
//! destination, a secret binding or a printer binding. An alias the host does not
//! define is an issue and the flow stays inert (the importer stores it disabled).

use reyin_model::label::{VariableDecl, VariableKind};
use serde_json::Value;

use crate::error::{FlowIssue, IssueCode, Sink};
use crate::model::{ActionKind, FlowDef};
use crate::pointer::Ptr;
use crate::trace::{Origin, Tracer};

/// What the host knows. New methods are added with default bodies that refuse.
pub trait HostAliases {
    /// Whether the host defines a connection with this alias and kind.
    fn has_connection(&self, alias: &str, kind: &str) -> bool;
    /// Whether the host defines a printer binding for this alias.
    fn has_printer(&self, alias: &str) -> bool;
    /// Whether the host has a template for this alias.
    fn has_template(&self, alias: &str) -> bool;
    /// Whether `field` may leave the machine towards `connection`. `field` is always a
    /// path below `trigger.payload`, such as `trigger.payload.name`: a value copied
    /// through `set_variable` or an earlier step is traced back to the payload field it
    /// came from before the host is asked. The default refuses everything.
    fn is_field_exportable(&self, connection: &str, field: &str) -> bool {
        let _ = (connection, field);
        false
    }
    /// Whether the response of a request to connection `from` may be sent on to
    /// connection `to` (a response sent back to its own connection is always fine).
    /// The default refuses.
    fn may_forward_response(&self, from: &str, to: &str) -> bool {
        let _ = (from, to);
        false
    }
    /// Whether the template holds a raw printer-command element. The default says yes,
    /// so a host that cannot tell gets the safe answer.
    fn template_has_raw_element(&self, alias: &str) -> bool {
        let _ = alias;
        true
    }
    /// The variables the template declares, or `None` when the host cannot tell (the
    /// default): then no key or kind check is made for that template.
    fn template_variables(&self, alias: &str) -> Option<Vec<VariableDecl>> {
        let _ = alias;
        None
    }
    /// Whether the literal `value` (a JSON string, number or boolean, never a
    /// placeholder) fits the variable `key` of the template, by the rule the print path
    /// applies to the same value. `None` means the host cannot tell (the default).
    fn value_fits_kind(&self, alias: &str, key: &str, value: &Value) -> Option<bool> {
        let _ = (alias, key, value);
        None
    }
    /// Whether the printer can print the media of the template (the options and stock size
    /// the print path's preflight checks first, and stock no wider than the head), asked about
    /// a literal `printer` alias and a literal `template` alias of a print step. `None` means
    /// the host cannot tell (the default), for example a printer or driver it cannot read; the
    /// answer must come from stored data alone and never contact a printer.
    fn printer_media_fits(&self, printer: &str, template: &str) -> Option<bool> {
        let _ = (printer, template);
        None
    }
}

/// Bind-time checks of a parsed flow against the host: unknown aliases
/// (`destination_not_in_host_config` and its printer and template forms), fields that
/// are not exportable (`field_not_exportable`) and raw elements in a print template
/// (`raw_element_in_automation`), and, where the host can tell, a `print_label.data` or
/// `run_batch.mapping` key the template does not declare (`unknown_template_variable`) or
/// a literal value of the wrong kind, or any value for a counter or QR variable
/// (`variable_kind_mismatch`), and a variable with no usable value at run time
/// (`template_variable_not_fed`), and a print step whose printer cannot print the media of its
/// template (`printer_media_mismatch`). Pure; asks the host only through [`HostAliases`].
#[must_use]
pub fn validate_against_host(def: &FlowDef, host: &dyn HostAliases) -> Vec<FlowIssue> {
    let mut sink = Sink::default();
    let root = Ptr::root();
    if let Some(r) = &def.requires {
        let base = root.child("requires");
        for (i, c) in r.connections.iter().flatten().enumerate() {
            if !host.has_connection(c.alias.as_str(), c.kind.as_str()) {
                sink.add(
                    IssueCode::DestinationNotInHostConfig,
                    &base.child("connections").index(i),
                );
            }
        }
        for (i, a) in r.printers.iter().flatten().enumerate() {
            if !host.has_printer(a.as_str()) {
                sink.add(
                    IssueCode::PrinterNotInHostConfig,
                    &base.child("printers").index(i),
                );
            }
        }
        for (i, a) in r.templates.iter().flatten().enumerate() {
            if !host.has_template(a.as_str()) {
                sink.add(
                    IssueCode::TemplateNotInHostConfig,
                    &base.child("templates").index(i),
                );
            }
        }
    }
    for (i, st) in def.steps.iter().enumerate() {
        let sp = root.child("steps").index(i).child("params");
        if st.action.kind.prints()
            && let Some(t) = st.action.params.get("template").and_then(Value::as_str)
            && host.template_has_raw_element(t)
        {
            sink.add(IssueCode::RawElementInAutomation, &sp.child("template"));
        }
        if st.action.kind.prints()
            && let Some(p) = st.action.params.get("printer").and_then(Value::as_str)
            && let Some(t) = st.action.params.get("template").and_then(Value::as_str)
            && host.printer_media_fits(p, t) == Some(false)
        {
            sink.add(IssueCode::PrinterMediaMismatch, &sp.child("printer"));
        }
        if let Some(t) = st.action.params.get("template").and_then(Value::as_str) {
            let field = match st.action.kind {
                ActionKind::PrintLabel => "data",
                ActionKind::RunBatch => "mapping",
                _ => continue,
            };
            // An absent `data` or `mapping` feeds nothing; a value that is not an object is
            // another check's finding.
            let empty = serde_json::Map::new();
            let fed = match st.action.params.get(field) {
                Some(Value::Object(m)) => Some(m),
                None => Some(&empty),
                _ => None,
            };
            if let Some(m) = fed
                && check_keys(host, t, m, &sp.child(field), &mut sink)
            {
                sink.add(IssueCode::TemplateVariableNotFed, &sp.child("template"));
            }
        }
    }
    for e in egress(def) {
        match &e.origin {
            Origin::Payload(field) if !host.is_field_exportable(&e.dest, field) => {
                sink.add(IssueCode::FieldNotExportable, &e.ptr);
            }
            Origin::Response(from)
                if *from != e.dest && !host.may_forward_response(from, &e.dest) =>
            {
                sink.add(IssueCode::FieldNotExportable, &e.ptr);
            }
            Origin::Untraceable => sink.add(IssueCode::UntraceableField, &e.ptr),
            _ => {}
        }
    }
    sink.issues
}

/// The keys of one `data` or `mapping` object against the template's declarations. A value
/// with a placeholder is never kind-checked: its type is known only at run time. `null` and the
/// empty string are an empty cell and are not kind-checked either (the not-fed check judges
/// them). A counter or a QR variable takes no value from a flow, whatever the value is: the
/// print port refuses such a key, so the bind check does too. Returns whether any variable
/// of the template has no usable value (see [`not_fed`]).
fn check_keys(
    host: &dyn HostAliases,
    template: &str,
    map: &serde_json::Map<String, Value>,
    base: &Ptr,
    sink: &mut Sink,
) -> bool {
    let Some(decls) = host.template_variables(template) else {
        return false;
    };
    for (k, v) in map {
        let ptr = base.child(k);
        // The first declaration of a key wins, as in the data layer.
        let Some(decl) = decls.iter().find(|d| d.key == *k) else {
            sink.add(IssueCode::UnknownTemplateVariable, &ptr);
            continue;
        };
        if matches!(decl.kind, VariableKind::Counter { .. } | VariableKind::Qr) {
            sink.add(IssueCode::VariableKindMismatch, &ptr);
            continue;
        }
        let literal = match v {
            Value::String(s) => !s.is_empty() && !s.contains("{{"),
            Value::Number(_) | Value::Bool(_) => true,
            _ => false,
        };
        if literal && host.value_fits_kind(template, k, v) == Some(false) {
            sink.add(IssueCode::VariableKindMismatch, &ptr);
        }
    }
    decls.iter().any(|d| not_fed(d, map))
}

/// Whether a variable has no usable value at run time, by the rule the template engine
/// applies (`null` and the empty string are an absent value, a placeholder is not judged
/// because its value is known only at run time). A counter is assigned by the engine and a
/// date with a rule is computed, so neither needs a value.
fn not_fed(decl: &VariableDecl, map: &serde_json::Map<String, Value>) -> bool {
    let fed = match map.get(&decl.key) {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    };
    let has_default = decl.default.as_ref().is_some_and(|d| !d.is_null());
    if fed || has_default {
        return false;
    }
    match &decl.kind {
        VariableKind::Counter { .. } | VariableKind::Date { rule: Some(_) } => false,
        // An absent choice is the empty text, which must be one of the options.
        VariableKind::Choice { options } => decl.required || !options.iter().any(String::is_empty),
        VariableKind::Text { .. }
        | VariableKind::Multiline { .. }
        | VariableKind::Number { .. }
        | VariableKind::Date { .. }
        | VariableKind::Boolean
        | VariableKind::Image
        | VariableKind::Secret { .. }
        | VariableKind::Qr => decl.required,
        // A kind this build does not know: the engine refuses it whatever the flow feeds.
        _ => false,
    }
}

/// One value that leaves the machine: to which connection, from which source.
pub(crate) struct Egress {
    pub step: usize,
    pub dest: String,
    pub origin: Origin,
    pub ptr: Ptr,
}

/// The run-time check of one egress entry against the host: the same rule as the bind
/// check in [`validate_against_host`].
pub(crate) fn egress_allowed(e: &Egress, host: &dyn HostAliases) -> bool {
    match &e.origin {
        Origin::Payload(field) => host.is_field_exportable(&e.dest, field),
        Origin::Response(from) => *from == e.dest || host.may_forward_response(from, &e.dest),
        Origin::Untraceable => false,
        Origin::Literal => true,
    }
}

/// Every value that leaves the machine, traced to its source. Only `http_request` and
/// `notify` to a connection send anything out. A payload field copied through a
/// variable or an earlier step is reported under the payload path it came from.
pub(crate) fn egress(def: &FlowDef) -> Vec<Egress> {
    let mut tracer = Tracer::new(def);
    let mut out = Vec::new();
    for (i, st) in def.steps.iter().enumerate() {
        let pp = Ptr::root().child("steps").index(i).child("params");
        let p = &st.action.params;
        let dest = match st.action.kind {
            ActionKind::HttpRequest | ActionKind::Notify => {
                p.get("connection").and_then(Value::as_str)
            }
            _ => None,
        };
        if let Some(dest) = dest.filter(|d| *d != "local") {
            let mut visit = |s: &str, ptr: Ptr| {
                for origin in tracer.of_str(s) {
                    if origin != Origin::Literal {
                        out.push(Egress {
                            step: i,
                            dest: dest.to_owned(),
                            origin,
                            ptr: ptr.clone(),
                        });
                    }
                }
            };
            if st.action.kind == ActionKind::HttpRequest {
                if let Some(s) = p.get("path").and_then(Value::as_str) {
                    visit(s, pp.child("path"));
                }
                if let Some(Value::Object(q)) = p.get("query") {
                    for (k, v) in q {
                        if let Some(s) = v.as_str() {
                            visit(s, pp.child("query").child(k));
                        }
                    }
                }
                if let Some(b) = p.get("body") {
                    walk(b, &pp.child("body"), &mut visit, 0);
                }
            } else if let Some(s) = p.get("message").and_then(Value::as_str) {
                visit(s, pp.child("message"));
            }
        }
        tracer.apply(st);
    }
    out
}

fn walk(v: &Value, ptr: &Ptr, f: &mut impl FnMut(&str, Ptr), depth: usize) {
    if depth > 64 {
        return;
    }
    match v {
        Value::String(s) => f(s, ptr.clone()),
        Value::Array(a) => a
            .iter()
            .enumerate()
            .for_each(|(i, x)| walk(x, &ptr.index(i), f, depth + 1)),
        Value::Object(m) => m
            .iter()
            .for_each(|(k, x)| walk(x, &ptr.child(k), f, depth + 1)),
        _ => {}
    }
}
