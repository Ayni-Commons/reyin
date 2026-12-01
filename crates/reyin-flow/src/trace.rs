//! Where a value comes from. A value that reaches a request is traced back through
//! `set_variable` steps and earlier step outputs to the payload fields it was copied
//! from, so neither the capability summary nor the host's egress check can be fooled by
//! moving a field through a variable.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::model::{ActionKind, FlowDef, Scalar, StepDef, TriggerSpec};
use crate::path::{Path, Root};
use crate::placeholder;

/// The source of a value.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Origin {
    /// A field of the event payload, as the path written in the file.
    Payload(String),
    /// The response of a request to this connection alias.
    Response(String),
    /// Text written in the file (a literal, a default). Never a payload field.
    Literal,
    /// A reference that cannot be traced to a source.
    Untraceable,
}

#[derive(Default)]
pub(crate) struct Tracer {
    vars: BTreeMap<String, BTreeSet<Origin>>,
    outputs: BTreeMap<String, BTreeSet<Origin>>,
}

impl Tracer {
    pub fn new(def: &FlowDef) -> Self {
        let mut t = Self::default();
        let inputs = match &def.trigger {
            TriggerSpec::Manual { inputs } => inputs.as_deref().unwrap_or(&[]),
            _ => &[],
        };
        for d in def.vars.iter().flatten().chain(inputs) {
            if !matches!(d.default, None | Some(Scalar::Null)) {
                t.vars
                    .entry(d.name.as_str().to_owned())
                    .or_default()
                    .insert(Origin::Literal);
            }
        }
        t
    }

    /// The sources of a path as seen by the step that is about to run.
    pub fn resolve(&self, p: &Path) -> BTreeSet<Origin> {
        let first = p.segments().first();
        match p.root() {
            Root::Trigger if p.is_trigger_payload() => {
                BTreeSet::from([Origin::Payload(p.to_string())])
            }
            // Event metadata (source, topic, received_at) and run facts are not buyer data.
            Root::Trigger if p.segments().len() == 1 => BTreeSet::new(),
            Root::Run => BTreeSet::new(),
            Root::Vars => first
                .and_then(|n| self.vars.get(n))
                .cloned()
                .unwrap_or_default(),
            Root::Steps => first
                .and_then(|n| self.outputs.get(n))
                .cloned()
                .unwrap_or_else(|| BTreeSet::from([Origin::Untraceable])),
            Root::Trigger | Root::Item | Root::Index => BTreeSet::from([Origin::Untraceable]),
        }
    }

    /// Sources of the text of a string with placeholders. Any literal text or default
    /// adds [`Origin::Literal`].
    pub fn of_str(&self, s: &str) -> BTreeSet<Origin> {
        let mut out = BTreeSet::new();
        let (Ok(list), Ok(rest)) = (placeholder::scan(s), placeholder::strip_placeholders(s))
        else {
            out.insert(Origin::Untraceable);
            return out;
        };
        if !rest.is_empty() {
            out.insert(Origin::Literal);
        }
        for ph in list {
            if ph.default.is_some() {
                out.insert(Origin::Literal);
            }
            out.extend(self.resolve(&ph.path));
        }
        out
    }

    pub fn of_value(&self, v: &Value, depth: usize) -> BTreeSet<Origin> {
        let mut out = BTreeSet::new();
        if depth > 64 {
            out.insert(Origin::Untraceable);
            return out;
        }
        match v {
            Value::String(s) => out = self.of_str(s),
            Value::Number(_) | Value::Bool(_) => {
                out.insert(Origin::Literal);
            }
            Value::Array(a) => a
                .iter()
                .for_each(|x| out.extend(self.of_value(x, depth + 1))),
            Value::Object(m) => m
                .values()
                .for_each(|x| out.extend(self.of_value(x, depth + 1))),
            Value::Null => {}
        }
        out
    }

    /// Records what a step leaves behind, after the step has been checked.
    pub fn apply(&mut self, st: &StepDef) {
        let p = &st.action.params;
        let out = match st.action.kind {
            ActionKind::SetVariable => {
                let o = p
                    .get("value")
                    .map(|v| self.of_value(v, 0))
                    .unwrap_or_default();
                if let Some(n) = p.get("name").and_then(Value::as_str) {
                    self.vars.entry(n.to_owned()).or_default().extend(o.clone());
                }
                o
            }
            ActionKind::HttpRequest => match p.get("connection").and_then(Value::as_str) {
                Some(c) => BTreeSet::from([Origin::Response(c.to_owned())]),
                None => BTreeSet::from([Origin::Untraceable]),
            },
            _ => BTreeSet::new(),
        };
        self.outputs.insert(st.id.as_str().to_owned(), out);
    }
}
