//! The evaluation context (section "Context and determinism" of the flow design): the
//! values a path can read, and a concrete context for a run.
//!
//! The evaluators read through the [`Context`] trait, so the engine, the tests and the
//! shared condition vectors can each supply values their own way. [`EvalContext`] is the
//! ready-made one: `trigger`, `vars`, `steps`, `run`, plus `item` and `index` for the rows
//! of a batch mapping. Nothing here reads the clock, the environment or a file.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use serde_json::Value;

use super::error::EvalError;
use crate::limits;
use crate::path::{Path, Root};

/// Most variables a run keeps.
pub const MAX_RUN_VARS: usize = 64;
/// Largest step output the context keeps, as JSON text, in bytes.
pub const MAX_STEP_OUTPUT_BYTES: usize = 1024 * 1024;
/// Largest value of one variable, as JSON text, in bytes.
pub const MAX_VAR_BYTES: usize = 64 * 1024;
/// Deepest nesting of any value the evaluators read or copy.
pub const MAX_VALUE_DEPTH: usize = 32;

/// What a path reads, in the form the condition evaluator compares.
///
/// An empty or missing value and an empty string are all [`Datum::Empty`]: a comparison on
/// them is false and `exists` is false (the shared condition vectors, row `exists-561`).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum Datum<'a> {
    /// Missing, JSON null or the empty string.
    Empty,
    /// Text.
    Text(Cow<'a, str>),
    /// A number, as exact decimal text (`-12`, `0.5`, `1.5e3`).
    Number(Cow<'a, str>),
    /// A boolean.
    Bool(bool),
    /// An array (only `contains` and `exists` accept it).
    Array(&'a [Value]),
    /// An object (only `exists` accepts it).
    Object,
}

impl<'a> Datum<'a> {
    /// The datum for a JSON value. `None` (a missing path) and null give [`Datum::Empty`].
    #[must_use]
    pub fn from_json(v: Option<&'a Value>) -> Self {
        match v {
            None | Some(Value::Null) => Self::Empty,
            Some(Value::String(s)) if s.is_empty() => Self::Empty,
            Some(Value::String(s)) => Self::Text(Cow::Borrowed(s)),
            Some(Value::Bool(b)) => Self::Bool(*b),
            Some(Value::Number(n)) => Self::Number(Cow::Owned(n.to_string())),
            Some(Value::Array(a)) => Self::Array(a),
            Some(Value::Object(_)) => Self::Object,
        }
    }
}

/// The values a path can read.
pub trait Context {
    /// The JSON value at `path`, or `None` when the path leads nowhere. Reading is total:
    /// it never fails and never panics.
    fn json(&self, path: &Path) -> Option<&Value>;

    /// The value at `path` as the condition evaluator sees it. The default derives it from
    /// [`Context::json`]; an implementor with values JSON cannot hold exactly (the shared
    /// condition vectors use exact decimals) overrides it.
    fn datum(&self, path: &Path) -> Datum<'_> {
        Datum::from_json(self.json(path))
    }
}

/// Follows `segments` below `v`. A segment names an object key, or an array index when it
/// is a decimal without a leading zero. Anything else leads nowhere.
#[must_use]
pub fn navigate<'a>(mut v: &'a Value, segments: &[String]) -> Option<&'a Value> {
    for seg in segments {
        v = match v {
            Value::Object(m) => m.get(seg.as_str())?,
            Value::Array(a) => {
                let b = seg.as_bytes();
                if b.is_empty()
                    || b.len() > 9
                    || !b.iter().all(u8::is_ascii_digit)
                    || (b.len() > 1 && b[0] == b'0')
                {
                    return None;
                }
                a.get(seg.parse::<usize>().ok()?)?
            }
            _ => return None,
        };
    }
    Some(v)
}

/// Whether `v` nests deeper than `max_depth`, counted without recursion.
pub(crate) fn deeper_than(v: &Value, max_depth: usize) -> bool {
    // At most this many nodes are visited; a larger value is the size check's business.
    let mut visits = 0_usize;
    let mut stack = vec![(v, 1_usize)];
    while let Some((v, d)) = stack.pop() {
        visits += 1;
        if d > max_depth {
            return true;
        }
        if visits > 1 << 16 {
            return false;
        }
        match v {
            Value::Array(a) => stack.extend(a.iter().map(|x| (x, d + 1))),
            Value::Object(m) => stack.extend(m.values().map(|x| (x, d + 1))),
            _ => {}
        }
    }
    false
}

/// The size of `v` as compact JSON text, counted without building it and without
/// recursion. `None` when it exceeds `budget` or nests deeper than [`MAX_VALUE_DEPTH`]:
/// the walk stops as soon as the budget is spent, so cost is bounded by the budget.
pub(crate) fn json_size_within(v: &Value, budget: usize) -> Option<usize> {
    let mut size = 0_usize;
    let mut stack = vec![(v, 1_usize)];
    while let Some((v, d)) = stack.pop() {
        if d > MAX_VALUE_DEPTH {
            return None;
        }
        // The size of this node first; its children are queued only if it fits, so a huge
        // array is refused before its elements are stacked.
        let (own, children) = match v {
            Value::Null => (4, 0),
            Value::Bool(b) => (if *b { 4 } else { 5 }, 0),
            Value::Number(n) => (n.to_string().len(), 0),
            Value::String(s) => (json_str_len(s, budget)?, 0),
            Value::Array(a) => (a.len().checked_add(2)?, a.len()),
            Value::Object(m) => (2, m.len()),
        };
        size = size.checked_add(own)?;
        if size > budget || size.checked_add(children)? > budget {
            return None;
        }
        match v {
            Value::Array(a) => stack.extend(a.iter().map(|x| (x, d + 1))),
            Value::Object(m) => {
                for (k, x) in m {
                    size = size.checked_add(json_str_len(k, budget)?)?.checked_add(2)?;
                    if size > budget {
                        return None;
                    }
                    stack.push((x, d + 1));
                }
            }
            _ => {}
        }
    }
    Some(size)
}

/// Facts about the run, readable as `run.id`, `run.flow`, `run.started_at`, `run.mode`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunFacts {
    /// The run id.
    pub id: String,
    /// The flow id.
    pub flow: String,
    /// When the run started, RFC 3339 (from the run's clock, never read here).
    pub started_at: String,
    /// `live` or `dry`.
    pub mode: String,
}

/// The event metadata, readable as `trigger.source`, `trigger.topic` and
/// `trigger.received_at`. The payload is `trigger.payload`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TriggerFacts {
    /// Where the event came from (a connection alias or `manual`, `schedule`).
    pub source: String,
    /// The topic or resource.
    pub topic: String,
    /// When the event was received, RFC 3339.
    pub received_at: String,
}

/// The context of one run. Built by the engine; the evaluators only read it.
///
/// `Debug` prints sizes only: payload, variables and step outputs may hold personal or
/// credential data and never reach a log through this type.
#[derive(Clone, Default)]
pub struct EvalContext {
    trigger: Value,
    run: Value,
    vars: BTreeMap<String, Value>,
    steps: BTreeMap<String, Value>,
    item: Option<Value>,
    index: Option<Value>,
}

impl fmt::Debug for EvalContext {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EvalContext")
            .field("vars", &self.vars.len())
            .field("steps", &self.steps.len())
            .field("item", &self.item.is_some())
            .finish_non_exhaustive()
    }
}

fn obj(pairs: [(&str, Value); 4]) -> Value {
    Value::Object(pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

impl EvalContext {
    /// A context for a run. `payload` becomes `trigger.payload`. `payload_budget` bounds
    /// the work of the checks too: they stop as soon as it is spent. [`Self::with_row`]
    /// clones the context, payload included.
    ///
    /// # Errors
    /// [`EvalError::TooComplex`] when the payload nests deeper than [`MAX_VALUE_DEPTH`];
    /// [`EvalError::TooLarge`] when it is larger than `payload_budget` bytes of JSON.
    pub fn new(
        trigger: TriggerFacts,
        payload: Value,
        run: RunFacts,
        payload_budget: usize,
    ) -> Result<Self, EvalError> {
        check_value(&payload, payload_budget)?;
        Ok(Self {
            trigger: obj([
                ("payload", payload),
                ("source", Value::String(trigger.source)),
                ("topic", Value::String(trigger.topic)),
                ("received_at", Value::String(trigger.received_at)),
            ]),
            run: obj([
                ("id", Value::String(run.id)),
                ("flow", Value::String(run.flow)),
                ("started_at", Value::String(run.started_at)),
                ("mode", Value::String(run.mode)),
            ]),
            ..Self::default()
        })
    }

    /// Sets or replaces `vars.<name>`. At most [`MAX_RUN_VARS`] variables, each at most
    /// [`MAX_VAR_BYTES`] of JSON.
    ///
    /// # Errors
    /// [`EvalError::TooLarge`] or [`EvalError::TooComplex`]; the variable is not stored.
    pub fn set_var(&mut self, name: &str, value: Value) -> Result<(), EvalError> {
        if !self.vars.contains_key(name) && self.vars.len() >= MAX_RUN_VARS {
            return Err(EvalError::TooLarge);
        }
        if name.len() > limits::MAX_VAR_NAME {
            return Err(EvalError::TooLarge);
        }
        check_value(&value, MAX_VAR_BYTES)?;
        self.vars.insert(name.to_owned(), value);
        Ok(())
    }

    /// Records the output of a finished step, readable as `steps.<id>.output`.
    ///
    /// # Errors
    /// [`EvalError::TooComplex`] when the output nests deeper than [`MAX_VALUE_DEPTH`];
    /// [`EvalError::TooLarge`] beyond [`MAX_STEP_OUTPUT_BYTES`].
    pub fn set_step_output(&mut self, id: &str, output: Value) -> Result<(), EvalError> {
        if id.len() > limits::MAX_STEP_ID {
            return Err(EvalError::TooLarge);
        }
        check_value(&output, MAX_STEP_OUTPUT_BYTES)?;
        let mut rec = serde_json::Map::new();
        rec.insert("output".to_owned(), output);
        self.steps.insert(id.to_owned(), Value::Object(rec));
        Ok(())
    }

    /// A copy of the context for one batch row: `item` is the row and `index` its number.
    ///
    /// # Errors
    /// [`EvalError::TooComplex`] or [`EvalError::TooLarge`] for a row beyond the limits
    /// (`row_budget` bytes of JSON).
    pub fn with_row(&self, item: Value, index: u64, row_budget: usize) -> Result<Self, EvalError> {
        check_value(&item, row_budget)?;
        let mut c = self.clone();
        c.item = Some(item);
        c.index = Some(Value::from(index));
        Ok(c)
    }
}

/// The length of `s` as a JSON string with quotes, or `None` when it exceeds `budget`. A
/// string longer than the budget is refused before it is scanned.
fn json_str_len(s: &str, budget: usize) -> Option<usize> {
    if s.len() > budget {
        return None;
    }
    let extra: usize = s
        .bytes()
        .map(|b| match b {
            b'"' | b'\\' => 1,
            0..=0x1f => 5,
            _ => 0,
        })
        .sum();
    Some(s.len() + extra + 2)
}

fn check_value(v: &Value, budget: usize) -> Result<(), EvalError> {
    if deeper_than(v, MAX_VALUE_DEPTH) {
        return Err(EvalError::TooComplex);
    }
    json_size_within(v, budget)
        .map(|_| ())
        .ok_or(EvalError::TooLarge)
}

impl Context for EvalContext {
    fn json(&self, path: &Path) -> Option<&Value> {
        let rest = path.segments();
        match path.root() {
            Root::Trigger => navigate(&self.trigger, rest),
            Root::Run => navigate(&self.run, rest),
            Root::Vars => {
                let (name, tail) = rest.split_first()?;
                navigate(self.vars.get(name)?, tail)
            }
            Root::Steps => {
                let (id, tail) = rest.split_first()?;
                navigate(self.steps.get(id)?, tail)
            }
            Root::Item => navigate(self.item.as_ref()?, rest),
            Root::Index => self.index.as_ref().filter(|_| rest.is_empty()),
        }
    }
}
