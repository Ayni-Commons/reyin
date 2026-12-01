//! Interpolation: `{{ path }}` and `{{ path ?? "literal" }}` inside the string parameters
//! of a step.
//!
//! * A string that is exactly one placeholder keeps the JSON type of its value (a number
//!   stays a number, an object stays an object); otherwise each placeholder is replaced by
//!   the scalar text of its value (a number as its JSON text, a boolean as `true` or
//!   `false`); an object or an array there is [`EvalError::NotScalar`].
//! * A missing path, or a null, without a `??` default is [`EvalError::MissingValue`],
//!   raised before any executor runs. An empty string is a value, not a missing one.
//! * A value is never expanded a second time: placeholders are found in the template only,
//!   so a payload that contains `{{ ... }}` stays text.
//! * Sizes are checked before anything is built: one result is at most 64 KiB, all results
//!   of one step together at most [`MAX_STEP_BYTES`], and a value larger than what is left
//!   is refused without copying it.
//! * There is no secret form: the placeholder grammar has no secret root, so `{{secret.x}}`
//!   is a bad template.
//! * `run_batch.mapping` is **not** resolved by [`resolve_params`]: it is passed on
//!   untouched and the executor resolves it for each row with [`resolve_mapping_row`]
//!   (deferred interpolation). A missing value in a row is a per-row `MissingValue`.

use serde_json::{Map, Value};

use super::context::{Context, MAX_VALUE_DEPTH, deeper_than, json_size_within};
use super::error::EvalError;
use super::url::{RequestTarget, encoded_len, has_unsafe_char, push_encoded, render_target_with};
use crate::limits;
use crate::model::ActionKind;
use crate::placeholder::{self, PlaceholderError};

/// Largest result of one interpolated string, in bytes.
pub const MAX_RESULT_BYTES: usize = limits::MAX_PARAM_STRING_BYTES;
/// Largest total of all results of one step, in bytes. (An engine limit chosen here: the
/// design bounds one string; without a total a step with many placeholders could expand
/// far beyond its file.)
pub const MAX_STEP_BYTES: usize = 256 * 1024;

/// How placeholder values enter the text.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    /// Keep the type when the whole string is one placeholder.
    Typed,
    /// Always text.
    Text,
    /// As `Typed`, but objects and arrays are refused (a mapping value).
    Scalar,
    /// Always text; each placeholder value is percent-encoded as one path segment.
    Segment,
}

/// What is left of the size allowance of one step.
pub(crate) struct Budget(usize);

impl Budget {
    pub(crate) fn step() -> Self {
        Self(MAX_STEP_BYTES)
    }

    pub(crate) fn take(&mut self, n: usize) -> Result<(), EvalError> {
        self.0 = self.0.checked_sub(n).ok_or(EvalError::TooLarge)?;
        Ok(())
    }

    fn cap(&self) -> usize {
        self.0.min(MAX_RESULT_BYTES)
    }
}

/// Interpolates one string; the result keeps the JSON type when the string is exactly one
/// placeholder.
///
/// ```
/// use reyin_flow::lang::{EvalContext, RunFacts, TriggerFacts, interpolate};
/// use serde_json::json;
///
/// let cx = EvalContext::new(
///     TriggerFacts { source: "shop".into(), topic: "order".into(), received_at: "2026-01-01T00:00:00Z".into() },
///     json!({ "qty": 3, "name": "Ana" }),
///     RunFacts { id: "r1".into(), flow: "f".into(), started_at: "2026-01-01T00:00:01Z".into(), mode: "live".into() },
///     4096,
/// ).unwrap();
/// assert_eq!(interpolate("{{trigger.payload.qty}}", &cx).unwrap(), json!(3));
/// assert_eq!(interpolate("n={{trigger.payload.qty}}", &cx).unwrap(), json!("n=3"));
/// assert_eq!(interpolate("{{trigger.payload.nope ?? \"x\"}}", &cx).unwrap(), json!("x"));
/// assert!(interpolate("{{trigger.payload.nope}}", &cx).is_err());
/// ```
///
/// # Errors
///
/// See [`EvalError`]; none carries a value.
pub fn interpolate(template: &str, cx: &dyn Context) -> Result<Value, EvalError> {
    render(template, cx, Mode::Typed, &mut Budget::step())
}

/// Interpolates one string into text (a notification message, for example).
///
/// # Errors
///
/// As [`interpolate`].
pub fn interpolate_text(template: &str, cx: &dyn Context) -> Result<String, EvalError> {
    match render(template, cx, Mode::Text, &mut Budget::step())? {
        Value::String(s) => Ok(s),
        _ => Err(EvalError::BadTemplate),
    }
}

/// One placeholder value as text. `None` for a missing value or a null.
fn scalar_text(v: Option<&Value>) -> Result<Option<std::borrow::Cow<'_, str>>, EvalError> {
    use std::borrow::Cow;
    Ok(match v {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(Cow::Borrowed(s.as_str())),
        Some(Value::Number(n)) => Some(Cow::Owned(n.to_string())),
        Some(Value::Bool(b)) => Some(Cow::Borrowed(if *b { "true" } else { "false" })),
        Some(Value::Array(_) | Value::Object(_)) => return Err(EvalError::NotScalar),
    })
}

pub(crate) fn render(
    template: &str,
    cx: &dyn Context,
    mode: Mode,
    budget: &mut Budget,
) -> Result<Value, EvalError> {
    if template.len() > MAX_RESULT_BYTES {
        return Err(EvalError::TooLarge);
    }
    if !template.contains("{{") && mode != Mode::Segment {
        budget.take(template.len())?;
        return Ok(Value::String(template.to_owned()));
    }
    let spans = placeholder::spans(template).map_err(|e| match e {
        PlaceholderError::Bad | PlaceholderError::BadPath => EvalError::BadTemplate,
    })?;
    // The whole string is one placeholder: the value keeps its type.
    if matches!(mode, Mode::Typed | Mode::Scalar)
        && let [(0, end, ph)] = spans.as_slice()
        && *end == template.len()
    {
        let found = cx.json(&ph.path).filter(|v| !v.is_null());
        return match (found, &ph.default) {
            (Some(v), _) => {
                if mode == Mode::Scalar && matches!(v, Value::Array(_) | Value::Object(_)) {
                    return Err(EvalError::NotScalar);
                }
                // A string counts its bytes (the cap is on the text); other values count
                // their JSON text, measured without building it.
                let size = match v {
                    Value::String(s) if s.len() <= budget.cap() => s.len(),
                    Value::String(_) => return Err(EvalError::TooLarge),
                    other => json_size_within(other, budget.cap()).ok_or(EvalError::TooLarge)?,
                };
                budget.take(size)?;
                Ok(v.clone())
            }
            (None, Some(d)) => {
                budget.take(d.len())?;
                Ok(Value::String(d.clone()))
            }
            (None, None) => Err(EvalError::MissingValue),
        };
    }
    let cap = budget.cap();
    let mut out = String::new();
    let mut at = 0;
    let push = |out: &mut String, s: &str, enc: bool| -> Result<(), EvalError> {
        let add = if enc { encoded_len(s) } else { s.len() };
        if out.len().saturating_add(add) > cap {
            return Err(EvalError::TooLarge);
        }
        if enc {
            push_encoded(out, s);
        } else {
            out.push_str(s);
        }
        Ok(())
    };
    for (start, end, ph) in &spans {
        push(&mut out, &template[at..*start], false)?;
        at = *end;
        let value = scalar_text(cx.json(&ph.path))?;
        let text = match (&value, &ph.default) {
            (Some(t), _) => t.as_ref(),
            (None, Some(d)) => d.as_str(),
            (None, None) => return Err(EvalError::MissingValue),
        };
        if mode == Mode::Segment {
            // A default is a value like any other (it is not part of the checked file path).
            // An empty value would leave an empty segment, which is another address.
            if text.is_empty() || has_unsafe_char(text) {
                return Err(EvalError::Policy);
            }
            push(&mut out, text, true)?;
        } else {
            push(&mut out, text, false)?;
        }
    }
    push(&mut out, &template[at..], false)?;
    budget.take(out.len())?;
    Ok(Value::String(out))
}

/// The step parameters after interpolation.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolvedParams {
    /// The parameters with every placeholder replaced. For `http_request` the `path` and
    /// `query` members are not here: see `target`. For `run_batch`, `mapping` is exactly as
    /// the file has it.
    pub params: Value,
    /// For `http_request`: the encoded request address.
    pub target: Option<RequestTarget>,
}

/// Resolves every placeholder of a step's `params` before the executor runs, except
/// `run_batch.mapping` (deferred). Object keys are never interpolated. Numbers, booleans
/// and nulls pass through.
///
/// # Errors
///
/// [`EvalError::MissingValue`] (not retryable, raised before the executor), the other
/// [`EvalError`] values for the cases they name.
pub fn resolve_params(
    kind: ActionKind,
    params: &Value,
    cx: &dyn Context,
) -> Result<ResolvedParams, EvalError> {
    let Value::Object(map) = params else {
        return Err(EvalError::BadTemplate);
    };
    if deeper_than(params, MAX_VALUE_DEPTH) {
        return Err(EvalError::TooComplex);
    }
    let mut budget = Budget::step();
    let mut out = Map::new();
    let (mut path, mut query) = (None, None);
    for (k, v) in map {
        match (kind, k.as_str()) {
            (ActionKind::RunBatch, "mapping") => {
                budget.take(json_size_within(v, budget.cap()).ok_or(EvalError::TooLarge)?)?;
                out.insert(k.clone(), v.clone());
            }
            (ActionKind::HttpRequest, "path") => path = Some(v),
            (ActionKind::HttpRequest, "query") => query = Some(v),
            _ => {
                out.insert(k.clone(), walk(v, cx, &mut budget, 1)?);
            }
        }
    }
    let target = if kind == ActionKind::HttpRequest {
        let Some(Value::String(p)) = path else {
            return Err(EvalError::BadTemplate);
        };
        let q = match query {
            None => None,
            Some(Value::Object(m)) => Some(m),
            Some(_) => return Err(EvalError::BadTemplate),
        };
        Some(render_target_with(p, q, cx, &mut budget)?)
    } else {
        None
    };
    Ok(ResolvedParams {
        params: Value::Object(out),
        target,
    })
}

fn walk(
    v: &Value,
    cx: &dyn Context,
    budget: &mut Budget,
    depth: usize,
) -> Result<Value, EvalError> {
    if depth > MAX_VALUE_DEPTH {
        return Err(EvalError::TooComplex);
    }
    Ok(match v {
        Value::String(s) => render(s, cx, Mode::Typed, budget)?,
        Value::Array(a) => Value::Array(
            a.iter()
                .map(|x| walk(x, cx, budget, depth + 1))
                .collect::<Result<_, _>>()?,
        ),
        Value::Object(m) => Value::Object(
            m.iter()
                .map(|(k, x)| Ok((k.clone(), walk(x, cx, budget, depth + 1)?)))
                .collect::<Result<_, EvalError>>()?,
        ),
        other => other.clone(),
    })
}

/// Resolves `run_batch.mapping` for one row: `cx` must carry the row as `item` and its
/// number as `index` ([`super::EvalContext::with_row`]). Every value must come out a
/// scalar. A missing value is [`EvalError::MissingValue`] for this row only.
///
/// # Errors
///
/// As [`resolve_params`], plus [`EvalError::NotScalar`] for an object or array value.
pub fn resolve_mapping_row(
    mapping: &Value,
    cx: &dyn Context,
) -> Result<Map<String, Value>, EvalError> {
    let Value::Object(m) = mapping else {
        return Err(EvalError::BadTemplate);
    };
    let mut budget = Budget::step();
    let mut out = Map::new();
    for (k, v) in m {
        let r = match v {
            Value::String(s) => render(s, cx, Mode::Scalar, &mut budget)?,
            Value::Number(_) | Value::Bool(_) => v.clone(),
            _ => return Err(EvalError::NotScalar),
        };
        out.insert(k.clone(), r);
    }
    Ok(out)
}
