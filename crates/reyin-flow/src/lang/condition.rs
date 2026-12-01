//! The condition evaluator (`when`).
//!
//! One typed rule set, the same as the label-pack include evaluator, and the two are
//! checked against the same vector file (`tests/corpus/conditions.json`):
//!
//! * text compares byte for byte, with no case folding and no patterns;
//! * numbers compare as exact decimals, never as floats; a decimal written as text is
//!   text (`"10.50"` is not a number);
//! * a missing path, a null and an empty string are all *empty*: `exists` is false and
//!   every comparison is false, whatever the operand;
//! * a value or an operand of the wrong kind is an error ([`EvalError::WrongKind`]), not a
//!   silent false: an error stops the run step rather than skipping or running it;
//! * `not` negates its child and passes an error through;
//! * `all` and `any` evaluate **every** child, and an error in any child is the result, so
//!   a data problem is never hidden by a child that happens to come first.
//!
//! The tree is checked against the format's limits (depth 8, 64 nodes, 16 children, 64
//! items in `in`, 1024 characters per string operand) before the first comparison, so a
//! hand-built tree cannot cost more than a parsed one.

use std::cmp::Ordering;

use super::context::{Context, Datum};
use super::decimal;
use super::error::EvalError;
use crate::limits;
use crate::model::{CmpOp, Condition, Operand, Scalar};

/// Evaluates a condition on a context.
///
/// ```
/// use reyin_flow::lang::{Datum, evaluate};
/// use reyin_flow::{Condition, CmpOp, Operand, Path, Scalar};
/// use reyin_flow::lang::Context;
/// use serde_json::{Value, json};
///
/// struct One(Value);
/// impl Context for One {
///     fn json(&self, _: &Path) -> Option<&Value> { Some(&self.0) }
/// }
/// let c = Condition::Cmp {
///     op: CmpOp::Ge,
///     path: Path::parse("vars.qty").unwrap(),
///     value: Operand::One(Scalar::Int(2)),
/// };
/// assert_eq!(evaluate(&c, &One(json!(2))), Ok(true));
/// assert_eq!(evaluate(&c, &One(json!(1))), Ok(false));
/// // A string is never a number: no coercion, and no silent false.
/// assert!(evaluate(&c, &One(json!("2"))).is_err());
/// ```
///
/// # Errors
///
/// [`EvalError::WrongKind`] for a value or operand of the wrong kind, and
/// [`EvalError::TooComplex`] for a tree beyond the format's limits or an empty `all` or
/// `any`.
pub fn evaluate(cond: &Condition, cx: &dyn Context) -> Result<bool, EvalError> {
    let mut nodes = 0;
    shape(cond, 1, &mut nodes)?;
    eval(cond, cx)
}

/// Checks depth, node count and list sizes, stopping at the first excess (so the check
/// itself recurses at most `MAX_CONDITION_DEPTH + 1` levels).
fn shape(c: &Condition, depth: usize, nodes: &mut usize) -> Result<(), EvalError> {
    *nodes += 1;
    if depth > limits::MAX_CONDITION_DEPTH || *nodes > limits::MAX_CONDITION_NODES {
        return Err(EvalError::TooComplex);
    }
    match c {
        Condition::All(l) | Condition::Any(l) => {
            if l.is_empty() || l.len() > limits::MAX_CONDITION_LIST {
                return Err(EvalError::TooComplex);
            }
            l.iter().try_for_each(|x| shape(x, depth + 1, nodes))
        }
        Condition::Not(x) => shape(x, depth + 1, nodes),
        Condition::Exists(_) => Ok(()),
        Condition::Cmp { value, .. } => match value {
            Operand::List(l) if l.len() > limits::MAX_IN_LIST => Err(EvalError::TooComplex),
            Operand::One(s) => scalar_ok(s),
            Operand::List(l) => l.iter().try_for_each(scalar_ok),
        },
    }
}

fn scalar_ok(s: &Scalar) -> Result<(), EvalError> {
    match s {
        Scalar::Str(t)
            if t.chars().take(limits::MAX_OPERAND_CHARS + 1).count()
                > limits::MAX_OPERAND_CHARS =>
        {
            Err(EvalError::TooComplex)
        }
        _ => Ok(()),
    }
}

fn eval(c: &Condition, cx: &dyn Context) -> Result<bool, EvalError> {
    match c {
        Condition::All(l) | Condition::Any(l) => {
            let all = matches!(c, Condition::All(_));
            let (mut acc, mut failed) = (all, false);
            for x in l {
                match eval(x, cx) {
                    Ok(b) if all => acc &= b,
                    Ok(b) => acc |= b,
                    Err(_) => failed = true,
                }
            }
            if failed {
                Err(EvalError::WrongKind)
            } else {
                Ok(acc)
            }
        }
        Condition::Not(x) => eval(x, cx).map(|b| !b),
        Condition::Exists(p) => Ok(!matches!(cx.datum(p), Datum::Empty)),
        Condition::Cmp { op, path, value } => compare(&cx.datum(path), *op, value),
    }
}

fn compare(value: &Datum<'_>, op: CmpOp, operand: &Operand) -> Result<bool, EvalError> {
    if matches!(value, Datum::Empty) {
        return Ok(false);
    }
    let wrong = Err(EvalError::WrongKind);
    match op {
        CmpOp::In => {
            let Operand::List(items) = operand else {
                return wrong;
            };
            let (mut hit, mut bad) = (false, false);
            for it in items {
                match equals(value, it) {
                    Some(true) => hit = true,
                    Some(false) => {}
                    None => bad = true,
                }
            }
            // A boolean takes no `in`; an item of the wrong kind anywhere is an error.
            if bad || matches!(value, Datum::Bool(_)) {
                return wrong;
            }
            Ok(hit)
        }
        CmpOp::Eq | CmpOp::Ne => {
            let Operand::One(s) = operand else {
                return wrong;
            };
            let eq = equals(value, s).ok_or(EvalError::WrongKind)?;
            Ok(if op == CmpOp::Eq { eq } else { !eq })
        }
        CmpOp::Gt | CmpOp::Ge | CmpOp::Lt | CmpOp::Le => {
            let (Datum::Number(n), Operand::One(Scalar::Int(i))) = (value, operand) else {
                return wrong;
            };
            let ord = decimal::cmp_with_int(n, *i).ok_or(EvalError::WrongKind)?;
            Ok(match op {
                CmpOp::Gt => ord == Ordering::Greater,
                CmpOp::Ge => ord != Ordering::Less,
                CmpOp::Lt => ord == Ordering::Less,
                _ => ord != Ordering::Greater,
            })
        }
        CmpOp::Contains | CmpOp::StartsWith | CmpOp::EndsWith => {
            let Operand::One(s) = operand else {
                return wrong;
            };
            match (value, s) {
                (Datum::Text(t), Scalar::Str(o)) => Ok(match op {
                    CmpOp::Contains => t.contains(o.as_str()),
                    CmpOp::StartsWith => t.starts_with(o.as_str()),
                    _ => t.ends_with(o.as_str()),
                }),
                // An array contains a scalar when one element equals it. An element of
                // another kind is simply not equal (membership, not comparison).
                (Datum::Array(a), _) if op == CmpOp::Contains => {
                    Ok(a.iter().any(|e| element_equals(e, s)))
                }
                _ => wrong,
            }
        }
    }
}

/// Equality of a typed value and a scalar; `None` when the kinds differ.
fn equals(value: &Datum<'_>, s: &Scalar) -> Option<bool> {
    match (value, s) {
        (Datum::Text(a), Scalar::Str(b)) => Some(a.as_ref() == b.as_str()),
        (Datum::Number(a), Scalar::Int(b)) => decimal::cmp_with_int(a, *b).map(Ordering::is_eq),
        (Datum::Bool(a), Scalar::Bool(b)) => Some(a == b),
        _ => None,
    }
}

fn element_equals(e: &serde_json::Value, s: &Scalar) -> bool {
    use serde_json::Value;
    match (e, s) {
        (Value::String(a), Scalar::Str(b)) => a == b,
        (Value::Bool(a), Scalar::Bool(b)) => a == b,
        (Value::Number(a), Scalar::Int(b)) => {
            decimal::cmp_with_int(&a.to_string(), *b).is_some_and(Ordering::is_eq)
        }
        _ => false,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::path::Path;
    use serde_json::{Value, json};

    struct Cx(Value);
    impl Context for Cx {
        fn json(&self, _: &Path) -> Option<&Value> {
            Some(&self.0)
        }
    }

    fn cmp(op: CmpOp, v: Operand) -> Condition {
        Condition::Cmp {
            op,
            path: Path::parse("vars.k").unwrap(),
            value: v,
        }
    }

    #[test]
    fn array_contains_scalar() {
        let c = cmp(CmpOp::Contains, Operand::One(Scalar::Str("b".into())));
        assert_eq!(evaluate(&c, &Cx(json!(["a", 1, "b"]))), Ok(true));
        assert_eq!(evaluate(&c, &Cx(json!(["a", 1]))), Ok(false));
        assert_eq!(evaluate(&c, &Cx(json!([]))), Ok(false));
        assert_eq!(
            evaluate(&c, &Cx(json!({"x": 1}))),
            Err(EvalError::WrongKind)
        );
    }

    #[test]
    fn hand_built_trees_are_bounded() {
        let mut c = Condition::Exists(Path::parse("vars.k").unwrap());
        for _ in 0..9 {
            c = Condition::Not(Box::new(c));
        }
        assert_eq!(evaluate(&c, &Cx(json!(1))), Err(EvalError::TooComplex));
        assert_eq!(
            evaluate(&Condition::All(vec![]), &Cx(json!(1))),
            Err(EvalError::TooComplex)
        );
    }
}
