//! From a JSON value to the typed model: types, ranges, grammars, unknown fields and
//! the deferred features. Cross references and the safety rules are in `validate`.
//!
//! Pointer convention: an issue about a missing field points at the object that lacks
//! it; an issue about a present value points at the value; an unknown field points at
//! the field.

use serde_json::{Map, Value};

use crate::error::{IssueCode, Sink};
use crate::ids::{Alias, ConnectionKind, FlowId, StepId, VarName, is_slug};
use crate::limits as lim;
use crate::model::{
    ActionKind, ActionSpec, CmpOp, Condition, ConnectionRef, FlowDef, FlowLimits, HistoryPolicy,
    Jitter, Meta, OnError, Operand, Requires, RetrySpec, Scalar, StepDef, TriggerSpec, VarDecl,
};
use crate::path::Path;
use crate::pointer::Ptr;

/// A JSON object being read: remembers which keys were used so the rest are reported.
pub(crate) struct Obj<'a> {
    pub(crate) map: &'a Map<String, Value>,
    ptr: Ptr,
    used: Vec<&'static str>,
}

impl<'a> Obj<'a> {
    pub(crate) fn new(v: &'a Value, ptr: &Ptr, sink: &mut Sink) -> Option<Self> {
        if let Value::Object(map) = v {
            Some(Self {
                map,
                ptr: ptr.clone(),
                used: Vec::new(),
            })
        } else {
            sink.add(IssueCode::WrongType, ptr);
            None
        }
    }

    pub(crate) fn opt(&mut self, key: &'static str) -> Option<(&'a Value, Ptr)> {
        self.used.push(key);
        self.map.get(key).map(|v| (v, self.ptr.child(key)))
    }

    pub(crate) fn req(&mut self, key: &'static str, sink: &mut Sink) -> Option<(&'a Value, Ptr)> {
        let r = self.opt(key);
        if r.is_none() {
            sink.add(IssueCode::MissingField, &self.ptr);
        }
        r
    }

    /// A feature that is planned but not in version 1: present means rejected.
    fn deferred(&mut self, key: &'static str, sink: &mut Sink) {
        self.used.push(key);
        if self.map.contains_key(key) {
            sink.add(IssueCode::DeferredFeature, &self.ptr.child(key));
        }
    }

    pub(crate) fn finish(self, sink: &mut Sink) {
        for k in self.map.keys() {
            if !self.used.contains(&k.as_str()) {
                sink.add(IssueCode::UnknownField, &self.ptr.child(k));
            }
        }
    }
}

pub(crate) fn get_str<'a>(
    v: &'a Value,
    ptr: &Ptr,
    chars: std::ops::RangeInclusive<usize>,
    sink: &mut Sink,
) -> Option<&'a str> {
    let Value::String(s) = v else {
        sink.add(IssueCode::WrongType, ptr);
        return None;
    };
    if !chars.contains(&s.chars().count()) {
        sink.add(IssueCode::OutOfRange, ptr);
        return None;
    }
    Some(s)
}

pub(crate) fn get_int(
    v: &Value,
    ptr: &Ptr,
    range: &std::ops::RangeInclusive<i64>,
    sink: &mut Sink,
) -> Option<i64> {
    let Some(n) = v.as_i64() else {
        sink.add(IssueCode::WrongType, ptr);
        return None;
    };
    if !range.contains(&n) {
        sink.add(IssueCode::OutOfRange, ptr);
        return None;
    }
    Some(n)
}

pub(crate) fn get_bool(v: &Value, ptr: &Ptr, sink: &mut Sink) -> Option<bool> {
    let b = v.as_bool();
    if b.is_none() {
        sink.add(IssueCode::WrongType, ptr);
    }
    b
}

pub(crate) fn get_arr<'a>(
    v: &'a Value,
    ptr: &Ptr,
    len: std::ops::RangeInclusive<usize>,
    sink: &mut Sink,
) -> Option<&'a [Value]> {
    let Value::Array(a) = v else {
        sink.add(IssueCode::WrongType, ptr);
        return None;
    };
    if !len.contains(&a.len()) {
        sink.add(IssueCode::OutOfRange, ptr);
        return None;
    }
    Some(a)
}

pub(crate) fn get_path(v: &Value, ptr: &Ptr, sink: &mut Sink) -> Option<Path> {
    let s = get_str(
        v,
        ptr,
        1..=lim::MAX_PATH_SEGMENTS * (lim::MAX_SEGMENT_CHARS + 1),
        sink,
    )?;
    let p = Path::parse(s);
    if p.is_none() {
        sink.add(IssueCode::BadPath, ptr);
    }
    p
}

pub(crate) fn get_alias(v: &Value, ptr: &Ptr, sink: &mut Sink) -> Option<Alias> {
    let s = get_str(v, ptr, 0..=lim::MAX_STEP_ID * 4, sink)?;
    let a = Alias::parse(s);
    if a.is_none() {
        sink.add(IssueCode::BadValue, ptr);
    }
    a
}

/// `Some(None)` when the key is absent, `Some(Some(t))` when present and valid, `None`
/// when present and invalid (the issue is in the sink).
fn opt_with<'a, T>(
    o: &mut Obj<'a>,
    key: &'static str,
    sink: &mut Sink,
    f: impl FnOnce(&'a Value, &Ptr, &mut Sink) -> Option<T>,
) -> Option<Option<T>> {
    match o.opt(key) {
        None => Some(None),
        Some((v, p)) => f(v, &p, sink).map(Some),
    }
}

fn req_with<'a, T>(
    o: &mut Obj<'a>,
    key: &'static str,
    sink: &mut Sink,
    f: impl FnOnce(&'a Value, &Ptr, &mut Sink) -> Option<T>,
) -> Option<T> {
    let (v, p) = o.req(key, sink)?;
    f(v, &p, sink)
}

/// The type gate runs first: a wrong file type or a future version gets a clear answer
/// before any field error.
fn gate(o: &mut Obj<'_>, sink: &mut Sink) {
    match o.req("format", sink) {
        Some((Value::String(s), _)) if s == "reyin-flow" => {}
        Some((Value::String(_), p)) => sink.add(IssueCode::WrongFormat, &p),
        Some((_, p)) => sink.add(IssueCode::WrongType, &p),
        None => {}
    }
    if let Some((v, p)) = o.req("format_version", sink) {
        match v.as_i64() {
            Some(1) => {}
            Some(n) if n > 1 => sink.add(IssueCode::UnsupportedVersion, &p),
            Some(_) => sink.add(IssueCode::WrongFormat, &p),
            None => sink.add(IssueCode::WrongType, &p),
        }
    }
}

pub(crate) fn build(root: &Value, sink: &mut Sink) -> Option<FlowDef> {
    let ptr = Ptr::root();
    let mut o = Obj::new(root, &ptr, sink)?;
    gate(&mut o, sink);
    if sink.has_errors() {
        return None;
    }

    let id = req_with(&mut o, "id", sink, |v, p, sink| {
        let s = get_str(v, p, 0..=lim::MAX_FLOW_ID * 4, sink)?;
        let id = FlowId::parse(s);
        if id.is_none() {
            sink.add(IssueCode::BadValue, p);
        }
        id
    });
    let name = req_with(&mut o, "name", sink, |v, p, sink| {
        get_str(v, p, lim::NAME_CHARS, sink).map(str::to_owned)
    });
    let description = opt_with(&mut o, "description", sink, |v, p, sink| {
        get_str(v, p, 0..=lim::MAX_DESCRIPTION_CHARS, sink).map(str::to_owned)
    });
    let revision = req_with(&mut o, "revision", sink, |v, p, sink| {
        get_int(v, p, &lim::REVISION, sink).and_then(|n| u32::try_from(n).ok())
    });
    let requires = opt_with(&mut o, "requires", sink, requires);
    let trigger = req_with(&mut o, "trigger", sink, trigger);
    let vars = opt_with(&mut o, "vars", sink, var_decls);
    let steps = req_with(&mut o, "steps", sink, steps);
    o.deferred("on_failure", sink);
    let limits = opt_with(&mut o, "limits", sink, limits);
    let history = opt_with(&mut o, "history", sink, history);
    let meta = opt_with(&mut o, "meta", sink, meta);
    o.finish(sink);
    if sink.has_errors() {
        return None;
    }
    Some(FlowDef {
        id: id?,
        name: name?,
        description: description?,
        revision: revision?,
        requires: requires?,
        trigger: trigger?,
        vars: vars?,
        steps: steps?,
        limits: limits?,
        history: history?,
        meta: meta?,
    })
}

fn requires(v: &Value, ptr: &Ptr, sink: &mut Sink) -> Option<Requires> {
    let mut o = Obj::new(v, ptr, sink)?;
    let connections = opt_with(&mut o, "connections", sink, |v, p, sink| {
        let items = get_arr(v, p, 0..=lim::MAX_CONNECTIONS, sink)?;
        let mut out = Some(Vec::new());
        for (i, it) in items.iter().enumerate() {
            let ip = p.index(i);
            let r = (|| {
                let mut c = Obj::new(it, &ip, sink)?;
                let alias = req_with(&mut c, "alias", sink, get_alias);
                let kind = req_with(&mut c, "kind", sink, |v, p, sink| {
                    let s = get_str(v, p, 0..=lim::MAX_KIND * 4, sink)?;
                    let k = ConnectionKind::parse(s);
                    if k.is_none() {
                        sink.add(IssueCode::BadValue, p);
                    }
                    k
                });
                c.finish(sink);
                Some(ConnectionRef {
                    alias: alias?,
                    kind: kind?,
                })
            })();
            match (r, out.as_mut()) {
                (Some(r), Some(v)) => v.push(r),
                _ => out = None,
            }
        }
        out
    });
    let printers = opt_with(&mut o, "printers", sink, |v, p, sink| {
        alias_list(v, p, lim::MAX_PRINTERS, sink)
    });
    let templates = opt_with(&mut o, "templates", sink, |v, p, sink| {
        alias_list(v, p, lim::MAX_TEMPLATES, sink)
    });
    o.finish(sink);
    Some(Requires {
        connections: connections?,
        printers: printers?,
        templates: templates?,
    })
}

/// A list of `{ "alias": ... }` objects.
fn alias_list(v: &Value, ptr: &Ptr, max: usize, sink: &mut Sink) -> Option<Vec<Alias>> {
    let items = get_arr(v, ptr, 0..=max, sink)?;
    let mut out = Some(Vec::new());
    for (i, it) in items.iter().enumerate() {
        let ip = ptr.index(i);
        let r = (|| {
            let mut c = Obj::new(it, &ip, sink)?;
            let alias = req_with(&mut c, "alias", sink, get_alias);
            c.finish(sink);
            alias
        })();
        match (r, out.as_mut()) {
            (Some(a), Some(v)) => v.push(a),
            _ => out = None,
        }
    }
    out
}

fn scalar(v: &Value, ptr: &Ptr, allow_null: bool, sink: &mut Sink) -> Option<Scalar> {
    match v {
        Value::Null if allow_null => Some(Scalar::Null),
        Value::Bool(b) => Some(Scalar::Bool(*b)),
        Value::Number(_) => v.as_i64().map(Scalar::Int).or_else(|| {
            sink.add(IssueCode::WrongType, ptr);
            None
        }),
        Value::String(_) => {
            get_str(v, ptr, 0..=lim::MAX_DEFAULT_CHARS, sink).map(|s| Scalar::Str(s.to_owned()))
        }
        _ => {
            sink.add(IssueCode::WrongType, ptr);
            None
        }
    }
}

fn var_decls(v: &Value, ptr: &Ptr, sink: &mut Sink) -> Option<Vec<VarDecl>> {
    let items = get_arr(v, ptr, 0..=lim::MAX_VARS, sink)?;
    let mut out = Some(Vec::new());
    for (i, it) in items.iter().enumerate() {
        let ip = ptr.index(i);
        let r = (|| {
            let mut c = Obj::new(it, &ip, sink)?;
            let name = req_with(&mut c, "name", sink, |v, p, sink| {
                let s = get_str(v, p, 0..=lim::MAX_VAR_NAME * 4, sink)?;
                let n = VarName::parse(s);
                if n.is_none() {
                    sink.add(IssueCode::BadValue, p);
                }
                n
            });
            let default = opt_with(&mut c, "default", sink, |v, p, sink| {
                scalar(v, p, true, sink)
            });
            c.finish(sink);
            Some(VarDecl {
                name: name?,
                default: default?,
            })
        })();
        match (r, out.as_mut()) {
            (Some(d), Some(v)) => v.push(d),
            _ => out = None,
        }
    }
    out
}

fn topic_like(v: &Value, ptr: &Ptr, sink: &mut Sink) -> Option<String> {
    let s = get_str(v, ptr, lim::TOPIC_CHARS, sink)?;
    if s.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b':' | b'-'))
    {
        Some(s.to_owned())
    } else {
        sink.add(IssueCode::BadValue, ptr);
        None
    }
}

fn secs(v: &Value, p: &Ptr, range: &std::ops::RangeInclusive<i64>, sink: &mut Sink) -> Option<u32> {
    get_int(v, p, range, sink).and_then(|n| u32::try_from(n).ok())
}

fn trigger(v: &Value, ptr: &Ptr, sink: &mut Sink) -> Option<TriggerSpec> {
    let mut o = Obj::new(v, ptr, sink)?;
    let (kind_v, kind_p) = o.req("kind", sink)?;
    let Value::String(kind) = kind_v else {
        sink.add(IssueCode::WrongType, &kind_p);
        return None;
    };

    match kind.as_str() {
        "manual" => {
            let inputs = opt_with(&mut o, "inputs", sink, var_decls);
            o.finish(sink);
            inputs.map(|inputs| TriggerSpec::Manual { inputs })
        }
        "webhook" => {
            let connection = req_with(&mut o, "connection", sink, get_alias);
            let topic = req_with(&mut o, "topic", sink, topic_like);
            let business_key = opt_with(&mut o, "business_key", sink, get_path);
            let version_key = opt_with(&mut o, "version_key", sink, get_path);
            let reconcile_secs = opt_with(&mut o, "reconcile_secs", sink, |v, p, sink| {
                secs(v, p, &lim::RECONCILE_SECS, sink)
            });
            o.finish(sink);
            (|| {
                Some(TriggerSpec::Webhook {
                    connection: connection?,
                    topic: topic?,
                    business_key: business_key?,
                    version_key: version_key?,
                    reconcile_secs: reconcile_secs?,
                })
            })()
        }
        "poll" => {
            let connection = req_with(&mut o, "connection", sink, get_alias);
            let resource = req_with(&mut o, "resource", sink, topic_like);
            let every_secs = req_with(&mut o, "every_secs", sink, |v, p, sink| {
                secs(v, p, &lim::POLL_EVERY_SECS, sink)
            });
            let business_key = opt_with(&mut o, "business_key", sink, get_path);
            let version_key = opt_with(&mut o, "version_key", sink, get_path);
            o.finish(sink);
            (|| {
                Some(TriggerSpec::Poll {
                    connection: connection?,
                    resource: resource?,
                    every_secs: every_secs?,
                    business_key: business_key?,
                    version_key: version_key?,
                })
            })()
        }
        "schedule" => {
            let every_secs = req_with(&mut o, "every_secs", sink, |v, p, sink| {
                secs(v, p, &lim::SCHEDULE_EVERY_SECS, sink)
            });
            o.deferred("cron", sink);
            o.deferred("timezone", sink);
            o.finish(sink);
            every_secs.map(|every_secs| TriggerSpec::Schedule { every_secs })
        }
        "file_watch" => {
            sink.add(IssueCode::DeferredTrigger, &kind_p);
            None
        }
        _ => {
            sink.add(IssueCode::BadValue, &kind_p);
            None
        }
    }
}

fn steps(v: &Value, ptr: &Ptr, sink: &mut Sink) -> Option<Vec<StepDef>> {
    let items = get_arr(v, ptr, lim::STEPS, sink)?;
    let mut out = Some(Vec::new());
    for (i, it) in items.iter().enumerate() {
        match (step(it, &ptr.index(i), sink), out.as_mut()) {
            (Some(s), Some(v)) => v.push(s),
            _ => out = None,
        }
    }
    out
}

fn step(v: &Value, ptr: &Ptr, sink: &mut Sink) -> Option<StepDef> {
    let mut o = Obj::new(v, ptr, sink)?;
    let id = req_with(&mut o, "id", sink, |v, p, sink| {
        let s = get_str(v, p, 0..=lim::MAX_STEP_ID * 4, sink)?;
        let id = StepId::parse(s);
        if id.is_none() {
            sink.add(IssueCode::BadValue, p);
        }
        id
    });
    let name = opt_with(&mut o, "name", sink, |v, p, sink| {
        get_str(v, p, 0..=lim::MAX_STEP_NAME_CHARS, sink).map(str::to_owned)
    });
    // The kind decides the action; an unknown kind is its own issue.
    let kind = req_with(&mut o, "kind", sink, |v, p, sink| {
        let s = get_str(v, p, 0..=lim::MAX_STEP_ID * 4, sink)?;
        let k = ActionKind::parse(s);
        if k.is_none() {
            sink.add(IssueCode::UnknownAction, p);
        }
        k
    });
    let params = req_with(&mut o, "params", sink, |v, p, sink| {
        if v.is_object() {
            Some(v.clone())
        } else {
            sink.add(IssueCode::WrongType, p);
            None
        }
    });
    let when = opt_with(&mut o, "when", sink, |v, p, sink| {
        let mut nodes = 0;
        condition(v, p, 1, &mut nodes, sink)
    });
    o.deferred("for_each", sink);
    let retry = opt_with(&mut o, "retry", sink, retry);
    let timeout_ms = opt_with(&mut o, "timeout_ms", sink, |v, p, sink| {
        get_int(v, p, &lim::TIMEOUT_MS, sink).and_then(|n| u32::try_from(n).ok())
    });
    let idempotent = opt_with(&mut o, "idempotent", sink, get_bool);
    let on_error = opt_with(&mut o, "on_error", sink, |v, p, sink| {
        let s = get_str(v, p, 0..=16, sink)?;
        let e = match s {
            "stop" => Some(OnError::Stop),
            "continue" => Some(OnError::Continue),
            "skip" => Some(OnError::Skip),
            _ => None,
        };
        if e.is_none() {
            sink.add(IssueCode::BadValue, p);
        }
        e
    });
    o.finish(sink);
    Some(StepDef {
        id: id?,
        name: name?,
        when: when?,
        action: ActionSpec {
            kind: kind?,
            params: params?,
        },
        retry: retry?,
        timeout_ms: timeout_ms?,
        idempotent: idempotent?,
        on_error: on_error?,
    })
}

fn retry(v: &Value, ptr: &Ptr, sink: &mut Sink) -> Option<RetrySpec> {
    let mut o = Obj::new(v, ptr, sink)?;
    let max_attempts = opt_with(&mut o, "max_attempts", sink, |v, p, sink| {
        get_int(v, p, &lim::RETRY_ATTEMPTS, sink).and_then(|n| u8::try_from(n).ok())
    });
    let initial_ms = opt_with(&mut o, "initial_ms", sink, |v, p, sink| {
        secs(v, p, &lim::RETRY_INITIAL_MS, sink)
    });
    let factor_percent = opt_with(&mut o, "factor_percent", sink, |v, p, sink| {
        get_int(v, p, &lim::RETRY_FACTOR_PERCENT, sink).and_then(|n| u16::try_from(n).ok())
    });
    let max_ms = opt_with(&mut o, "max_ms", sink, |v, p, sink| {
        secs(v, p, &lim::RETRY_MAX_MS, sink)
    });
    let jitter = opt_with(&mut o, "jitter", sink, |v, p, sink| {
        let s = get_str(v, p, 0..=16, sink)?;
        let j = match s {
            "none" => Some(Jitter::None),
            "full" => Some(Jitter::Full),
            _ => None,
        };
        if j.is_none() {
            sink.add(IssueCode::BadValue, p);
        }
        j
    });
    o.finish(sink);
    let (max_attempts, initial_ms, factor_percent, max_ms, jitter) = (
        max_attempts?,
        initial_ms?,
        factor_percent?,
        max_ms?,
        jitter?,
    );
    if let (Some(i), Some(m)) = (initial_ms, max_ms)
        && i > m
    {
        sink.add(IssueCode::OutOfRange, &ptr.child("initial_ms"));
        return None;
    }
    Some(RetrySpec {
        max_attempts,
        initial_ms,
        factor_percent,
        max_ms,
        jitter,
    })
}

/// A condition: exactly one of `all`, `any`, `not`, `exists` or an `op` comparison.
/// `depth` counts this node (the root is 1); `nodes` counts every node of the tree.
/// The limits are checked before descending, so a hostile tree is cut at once.
fn condition(
    v: &Value,
    ptr: &Ptr,
    depth: usize,
    nodes: &mut usize,
    sink: &mut Sink,
) -> Option<Condition> {
    if depth > lim::MAX_CONDITION_DEPTH {
        sink.add(IssueCode::ConditionTooDeep, ptr);
        return None;
    }
    *nodes += 1;
    if *nodes > lim::MAX_CONDITION_NODES {
        if *nodes == lim::MAX_CONDITION_NODES + 1 {
            sink.add(IssueCode::ConditionTooLarge, ptr);
        }
        return None;
    }
    let Value::Object(map) = v else {
        sink.add(IssueCode::WrongType, ptr);
        return None;
    };
    if map.is_empty() {
        sink.add(IssueCode::EmptyCondition, ptr);
        return None;
    }
    // Any key outside the grammar is an unknown condition key (this covers the
    // operators and keys the format refuses: `matches`, `regex`, `eval`, `expr`).
    for k in map.keys() {
        if !matches!(
            k.as_str(),
            "all" | "any" | "not" | "exists" | "op" | "path" | "value"
        ) {
            sink.add(IssueCode::UnknownConditionKey, &ptr.child(k));
            return None;
        }
    }
    let combinators = ["all", "any", "not", "exists", "op"]
        .iter()
        .filter(|k| map.contains_key(**k))
        .count();
    if combinators != 1 {
        sink.add(
            if combinators == 0 {
                IssueCode::MissingField
            } else {
                IssueCode::BadValue
            },
            ptr,
        );
        return None;
    }
    if let Some(list) = map.get("all").or_else(|| map.get("any")) {
        let key = if map.contains_key("all") {
            "all"
        } else {
            "any"
        };
        if map.len() != 1 {
            sink.add(IssueCode::BadValue, ptr);
            return None;
        }
        let lp = ptr.child(key);
        let Value::Array(items) = list else {
            sink.add(IssueCode::WrongType, &lp);
            return None;
        };
        if items.is_empty() {
            sink.add(IssueCode::EmptyCondition, &lp);
            return None;
        }
        if items.len() > lim::MAX_CONDITION_LIST {
            sink.add(IssueCode::OutOfRange, &lp);
            return None;
        }
        let mut subs = Some(Vec::new());
        for (i, it) in items.iter().enumerate() {
            match (
                condition(it, &lp.index(i), depth + 1, nodes, sink),
                subs.as_mut(),
            ) {
                (Some(c), Some(v)) => v.push(c),
                _ => subs = None,
            }
        }
        return subs.map(|s| {
            if key == "all" {
                Condition::All(s)
            } else {
                Condition::Any(s)
            }
        });
    }
    if let Some(inner) = map.get("not") {
        if map.len() != 1 {
            sink.add(IssueCode::BadValue, ptr);
            return None;
        }
        return condition(inner, &ptr.child("not"), depth + 1, nodes, sink)
            .map(|c| Condition::Not(Box::new(c)));
    }
    if let Some(p) = map.get("exists") {
        if map.len() != 1 {
            sink.add(IssueCode::BadValue, ptr);
            return None;
        }
        return get_path(p, &ptr.child("exists"), sink).map(Condition::Exists);
    }
    // A comparison: op, path and value, nothing else.
    let mut o = Obj::new(v, ptr, sink)?;
    let op = req_with(&mut o, "op", sink, |v, p, sink| {
        let Value::String(s) = v else {
            sink.add(IssueCode::WrongType, p);
            return None;
        };
        let op = CmpOp::parse(s);
        if op.is_none() {
            sink.add(IssueCode::UnknownConditionKey, p);
        }
        op
    });
    let path = req_with(&mut o, "path", sink, get_path);
    let value = req_with(&mut o, "value", sink, |v, p, sink| operand(v, p, op, sink));
    o.finish(sink);
    Some(Condition::Cmp {
        op: op?,
        path: path?,
        value: value?,
    })
}

fn operand(v: &Value, ptr: &Ptr, op: Option<CmpOp>, sink: &mut Sink) -> Option<Operand> {
    let one = |v: &Value, p: &Ptr, sink: &mut Sink| -> Option<Scalar> {
        match v {
            Value::String(_) => {
                get_str(v, p, 0..=lim::MAX_OPERAND_CHARS, sink).map(|s| Scalar::Str(s.to_owned()))
            }
            _ => scalar(v, p, false, sink),
        }
    };
    match (v, op) {
        (Value::Array(items), Some(CmpOp::In)) => {
            if items.len() > lim::MAX_IN_LIST {
                sink.add(IssueCode::OutOfRange, ptr);
                return None;
            }
            let mut out = Some(Vec::new());
            for (i, it) in items.iter().enumerate() {
                match (one(it, &ptr.index(i), sink), out.as_mut()) {
                    (Some(s), Some(v)) => v.push(s),
                    _ => out = None,
                }
            }
            out.map(Operand::List)
        }
        (Value::Array(_), _) | (_, Some(CmpOp::In)) => {
            sink.add(IssueCode::WrongType, ptr);
            None
        }
        (v, Some(CmpOp::StartsWith | CmpOp::EndsWith)) if !v.is_string() => {
            sink.add(IssueCode::WrongType, ptr);
            None
        }
        (v, _) => one(v, ptr, sink).map(Operand::One),
    }
}

fn limits(v: &Value, ptr: &Ptr, sink: &mut Sink) -> Option<FlowLimits> {
    let mut o = Obj::new(v, ptr, sink)?;
    let per_run = opt_with(&mut o, "max_prints_per_run", sink, |v, p, sink| {
        secs(v, p, &lim::MAX_PRINTS_PER_RUN, sink)
    });
    let per_day = opt_with(&mut o, "max_prints_per_day", sink, |v, p, sink| {
        secs(v, p, &lim::MAX_PRINTS_PER_DAY, sink)
    });
    let timeout = opt_with(&mut o, "run_timeout_secs", sink, |v, p, sink| {
        secs(v, p, &lim::RUN_TIMEOUT_SECS, sink)
    });
    let in_flight = opt_with(&mut o, "max_runs_in_flight", sink, |v, p, sink| {
        get_int(v, p, &lim::MAX_RUNS_IN_FLIGHT, sink).and_then(|n| u8::try_from(n).ok())
    });
    o.finish(sink);
    Some(FlowLimits {
        max_prints_per_run: per_run?,
        max_prints_per_day: per_day?,
        run_timeout_secs: timeout?,
        max_runs_in_flight: in_flight?,
    })
}

fn history(v: &Value, ptr: &Ptr, sink: &mut Sink) -> Option<HistoryPolicy> {
    let mut o = Obj::new(v, ptr, sink)?;
    let keep = path_list(&mut o, "keep", sink);
    let redact = path_list(&mut o, "redact", sink);
    o.finish(sink);
    Some(HistoryPolicy {
        keep: keep?,
        redact: redact?,
    })
}

fn meta(v: &Value, ptr: &Ptr, sink: &mut Sink) -> Option<Meta> {
    let Value::Object(map) = v else {
        sink.add(IssueCode::WrongType, ptr);
        return None;
    };
    if map.len() > lim::MAX_META_KEYS {
        sink.add(IssueCode::OutOfRange, ptr);
        return None;
    }
    let mut out = Some(Meta::new());
    for (k, val) in map {
        let p = ptr.child(k);
        if !k.starts_with("x-") || !is_meta_key(k) {
            sink.add(IssueCode::UnknownField, &p);
            out = None;
            continue;
        }
        match (
            get_str(val, &p, 0..=lim::MAX_META_VALUE_CHARS, sink),
            out.as_mut(),
        ) {
            (Some(s), Some(m)) => {
                m.insert(k.clone(), s.to_owned());
            }
            _ => out = None,
        }
    }
    out
}

fn is_meta_key(k: &str) -> bool {
    k.len() <= 64 && is_slug(&k[2..], 62)
}

fn path_list(o: &mut Obj<'_>, key: &'static str, sink: &mut Sink) -> Option<Option<Vec<Path>>> {
    opt_with(o, key, sink, |v, p, sink| {
        let items = get_arr(v, p, 0..=lim::MAX_HISTORY_PATHS, sink)?;
        let mut out = Some(Vec::new());
        for (i, it) in items.iter().enumerate() {
            match (get_path(it, &p.index(i), sink), out.as_mut()) {
                (Some(x), Some(v)) => v.push(x),
                _ => out = None,
            }
        }
        out
    })
}
