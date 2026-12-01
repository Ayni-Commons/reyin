//! Canonical bytes and the definition hash (file format section 7).
//!
//! Canonical form: `meta` dropped, object keys sorted by the UTF-8 bytes of the key at
//! every level, no whitespace, strings escaped minimally (`"`, `\` and controls as
//! `\u00xx` in lowercase hex), integers in plain decimal, arrays in order. Defaults are
//! not filled in, so the hash is of what the author wrote. Nothing derived from a
//! secret enters the bytes: a flow file holds none.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::model::{
    CmpOp, Condition, FlowDef, FlowLimits, HistoryPolicy, Operand, Requires, RetrySpec, Scalar,
    StepDef, TriggerSpec, VarDecl,
};
use crate::path::Path;

fn s(v: &str) -> Value {
    Value::String(v.to_owned())
}

fn n(v: impl Into<i64>) -> Value {
    Value::Number(v.into().into())
}

fn paths(p: &[Path]) -> Value {
    Value::Array(p.iter().map(|p| s(&p.to_string())).collect())
}

fn scalar(v: &Scalar) -> Value {
    match v {
        Scalar::Null => Value::Null,
        Scalar::Bool(b) => Value::Bool(*b),
        Scalar::Int(i) => n(*i),
        Scalar::Str(x) => s(x),
    }
}

fn var_decls(v: &[VarDecl]) -> Value {
    Value::Array(
        v.iter()
            .map(|d| {
                let mut m = Map::new();
                m.insert("name".into(), s(d.name.as_str()));
                if let Some(x) = &d.default {
                    m.insert("default".into(), scalar(x));
                }
                Value::Object(m)
            })
            .collect(),
    )
}

fn alias_objects(a: &[crate::ids::Alias]) -> Value {
    Value::Array(
        a.iter()
            .map(|a| {
                let mut m = Map::new();
                m.insert("alias".into(), s(a.as_str()));
                Value::Object(m)
            })
            .collect(),
    )
}

fn requires(r: &Requires) -> Value {
    let mut m = Map::new();
    if let Some(c) = &r.connections {
        m.insert(
            "connections".into(),
            Value::Array(
                c.iter()
                    .map(|c| {
                        let mut x = Map::new();
                        x.insert("alias".into(), s(c.alias.as_str()));
                        x.insert("kind".into(), s(c.kind.as_str()));
                        Value::Object(x)
                    })
                    .collect(),
            ),
        );
    }
    if let Some(p) = &r.printers {
        m.insert("printers".into(), alias_objects(p));
    }
    if let Some(t) = &r.templates {
        m.insert("templates".into(), alias_objects(t));
    }
    Value::Object(m)
}

fn trigger(t: &TriggerSpec) -> Value {
    let mut m = Map::new();
    m.insert("kind".into(), s(t.kind_str()));
    match t {
        TriggerSpec::Manual { inputs } => {
            if let Some(i) = inputs {
                m.insert("inputs".into(), var_decls(i));
            }
        }
        TriggerSpec::Webhook {
            connection,
            topic,
            business_key,
            version_key,
            reconcile_secs,
        } => {
            m.insert("connection".into(), s(connection.as_str()));
            m.insert("topic".into(), s(topic));
            if let Some(k) = business_key {
                m.insert("business_key".into(), s(&k.to_string()));
            }
            if let Some(k) = version_key {
                m.insert("version_key".into(), s(&k.to_string()));
            }
            if let Some(r) = reconcile_secs {
                m.insert("reconcile_secs".into(), n(*r));
            }
        }
        TriggerSpec::Poll {
            connection,
            resource,
            every_secs,
            business_key,
            version_key,
        } => {
            m.insert("connection".into(), s(connection.as_str()));
            m.insert("resource".into(), s(resource));
            m.insert("every_secs".into(), n(*every_secs));
            if let Some(k) = business_key {
                m.insert("business_key".into(), s(&k.to_string()));
            }
            if let Some(k) = version_key {
                m.insert("version_key".into(), s(&k.to_string()));
            }
        }
        TriggerSpec::Schedule { every_secs } => {
            m.insert("every_secs".into(), n(*every_secs));
        }
    }
    Value::Object(m)
}

fn operand(o: &Operand) -> Value {
    match o {
        Operand::One(x) => scalar(x),
        Operand::List(l) => Value::Array(l.iter().map(scalar).collect()),
    }
}

fn condition(c: &Condition) -> Value {
    let mut m = Map::new();
    match c {
        Condition::All(l) => {
            m.insert(
                "all".into(),
                Value::Array(l.iter().map(condition).collect()),
            );
        }
        Condition::Any(l) => {
            m.insert(
                "any".into(),
                Value::Array(l.iter().map(condition).collect()),
            );
        }
        Condition::Not(c) => {
            m.insert("not".into(), condition(c));
        }
        Condition::Exists(p) => {
            m.insert("exists".into(), s(&p.to_string()));
        }
        Condition::Cmp { op, path, value } => {
            m.insert("op".into(), s(CmpOp::as_str(*op)));
            m.insert("path".into(), s(&path.to_string()));
            m.insert("value".into(), operand(value));
        }
    }
    Value::Object(m)
}

fn retry(r: &RetrySpec) -> Value {
    let mut m = Map::new();
    if let Some(v) = r.max_attempts {
        m.insert("max_attempts".into(), n(v));
    }
    if let Some(v) = r.initial_ms {
        m.insert("initial_ms".into(), n(v));
    }
    if let Some(v) = r.factor_percent {
        m.insert("factor_percent".into(), n(v));
    }
    if let Some(v) = r.max_ms {
        m.insert("max_ms".into(), n(v));
    }
    if let Some(v) = r.jitter {
        m.insert("jitter".into(), s(v.as_str()));
    }
    Value::Object(m)
}

fn step(st: &StepDef) -> Value {
    let mut m = Map::new();
    m.insert("id".into(), s(st.id.as_str()));
    if let Some(x) = &st.name {
        m.insert("name".into(), s(x));
    }
    m.insert("kind".into(), s(st.action.kind.as_str()));
    m.insert("params".into(), st.action.params.clone());
    if let Some(c) = &st.when {
        m.insert("when".into(), condition(c));
    }
    if let Some(r) = &st.retry {
        m.insert("retry".into(), retry(r));
    }
    if let Some(t) = st.timeout_ms {
        m.insert("timeout_ms".into(), n(t));
    }
    if let Some(b) = st.idempotent {
        m.insert("idempotent".into(), Value::Bool(b));
    }
    if let Some(e) = st.on_error {
        m.insert("on_error".into(), s(e.as_str()));
    }
    Value::Object(m)
}

fn limits(l: &FlowLimits) -> Value {
    let mut m = Map::new();
    if let Some(v) = l.max_prints_per_run {
        m.insert("max_prints_per_run".into(), n(v));
    }
    if let Some(v) = l.max_prints_per_day {
        m.insert("max_prints_per_day".into(), n(v));
    }
    if let Some(v) = l.run_timeout_secs {
        m.insert("run_timeout_secs".into(), n(v));
    }
    if let Some(v) = l.max_runs_in_flight {
        m.insert("max_runs_in_flight".into(), n(v));
    }
    Value::Object(m)
}

fn history(h: &HistoryPolicy) -> Value {
    let mut m = Map::new();
    if let Some(k) = &h.keep {
        m.insert("keep".into(), paths(k));
    }
    if let Some(r) = &h.redact {
        m.insert("redact".into(), paths(r));
    }
    Value::Object(m)
}

/// The definition as a JSON value, `meta` left out.
pub(crate) fn to_value(d: &FlowDef) -> Value {
    let mut m = Map::new();
    m.insert("format".into(), s("reyin-flow"));
    m.insert("format_version".into(), n(1));
    m.insert("id".into(), s(d.id.as_str()));
    m.insert("name".into(), s(&d.name));
    if let Some(x) = &d.description {
        m.insert("description".into(), s(x));
    }
    m.insert("revision".into(), n(d.revision));
    if let Some(r) = &d.requires {
        m.insert("requires".into(), requires(r));
    }
    m.insert("trigger".into(), trigger(&d.trigger));
    if let Some(v) = &d.vars {
        m.insert("vars".into(), var_decls(v));
    }
    m.insert(
        "steps".into(),
        Value::Array(d.steps.iter().map(step).collect()),
    );
    if let Some(l) = &d.limits {
        m.insert("limits".into(), limits(l));
    }
    if let Some(h) = &d.history {
        m.insert("history".into(), history(h));
    }
    Value::Object(m)
}

/// Appends the canonical form of `v` (keys sorted by UTF-8 bytes, no whitespace).
pub(crate) fn write_value(v: &Value, out: &mut Vec<u8>) {
    match v {
        Value::Null => out.extend_from_slice(b"null"),
        Value::Bool(true) => out.extend_from_slice(b"true"),
        Value::Bool(false) => out.extend_from_slice(b"false"),
        Value::Number(x) => out.extend_from_slice(x.to_string().as_bytes()),
        Value::String(x) => write_str(x, out),
        Value::Array(a) => {
            out.push(b'[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_value(x, out);
            }
            out.push(b']');
        }
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
            out.push(b'{');
            for (i, k) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_str(k, out);
                out.push(b':');
                if let Some(x) = m.get(k) {
                    write_value(x, out);
                }
            }
            out.push(b'}');
        }
    }
}

fn write_str(x: &str, out: &mut Vec<u8>) {
    out.push(b'"');
    for c in x.chars() {
        match c {
            '"' => out.extend_from_slice(b"\\\""),
            '\\' => out.extend_from_slice(b"\\\\"),
            c if (c as u32) < 0x20 => {
                out.extend_from_slice(format!("\\u{:04x}", c as u32).as_bytes());
            }
            c => {
                let mut buf = [0u8; 4];
                out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
            }
        }
    }
    out.push(b'"');
}

/// The canonical bytes of a definition (file format section 7).
#[must_use]
pub fn canonical_bytes(def: &FlowDef) -> Vec<u8> {
    let mut out = Vec::new();
    write_value(&to_value(def), &mut out);
    out
}

/// SHA-256 of [`canonical_bytes`].
#[must_use]
pub fn definition_hash(def: &FlowDef) -> [u8; 32] {
    Sha256::digest(canonical_bytes(def)).into()
}

/// SHA-256 of the canonical bytes of `def` with its `revision` set to 0: the hash of what a
/// flow does, whatever its edit counter says. Approval is bound to it: a new revision that
/// differs from the approved one in any member but `revision` (and `meta`, which is not in the
/// canonical form) has another content hash.
#[must_use]
pub fn content_hash(def: &FlowDef) -> [u8; 32] {
    let mut same = def.clone();
    same.revision = 0;
    definition_hash(&same)
}

/// Lowercase hex of a 32-byte hash.
#[must_use]
pub fn hex(hash: &[u8; 32]) -> String {
    use std::fmt::Write;
    hash.iter().fold(String::with_capacity(64), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}
