//! The include-condition evaluator (LP1 section 3.5, LP-700).
//!
//! One typed rule set, evaluated on the value that a binding's conversion
//! gives. Text compares byte for byte with no case folding. Numbers compare as
//! exact decimals and never as floats. A kind other than text, number or
//! boolean compares as the text of its canonical form. An empty or missing
//! cell makes every comparison false, whatever the operand. An operand of the
//! wrong kind, or a cell that failed its conversion, is an error
//! ([`IncludeError`]): the entry is `Invalid`, never silently false.
//!
//! Decision (the safer reading, LP-700): `all` and `any` evaluate every child
//! and report an error if any child is an error, so a data problem is never
//! hidden by a child that happens to come first. The flow evaluator must give
//! the same results on `tests/corpus/conditions.json`.

use std::cmp::Ordering;

use crate::mapping::ColumnRef;
use crate::pack::model::{CmpOp, Operand, PackCondition, Scalar};

/// The error of an include condition: the stable issue code `pack-include-error`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("pack-include-error: the condition cannot be evaluated on this data")]
pub struct IncludeError;

/// The typed value of a key (what the binding's conversion gave).
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum CondValue {
    /// An empty or missing cell, of any kind.
    Empty,
    /// Text, or the canonical text of another kind (dates).
    Text(String),
    /// A number, as its exact canonical decimal text (`-12`, `0.5`, `1.5e3`).
    Number(String),
    /// A boolean.
    Bool(bool),
}

/// The data an include condition reads.
pub trait ConditionContext {
    /// The typed value of the variable `key`.
    ///
    /// # Errors
    /// [`IncludeError`] when the cell failed the binding's conversion.
    fn value(&self, key: &str) -> Result<CondValue, IncludeError>;

    /// The raw text of the cell of `column` on the composed row.
    ///
    /// # Errors
    /// [`IncludeError`] when the column cannot be read.
    fn cell(&self, column: &ColumnRef) -> Result<String, IncludeError>;
}

impl PackCondition {
    /// Evaluate the condition on `cx`.
    ///
    /// ```
    /// use reyin_data::pack::{CondValue, ConditionContext, IncludeError, PackCondition};
    /// use reyin_data::ColumnRef;
    /// struct One(i64);
    /// impl ConditionContext for One {
    ///     fn value(&self, _: &str) -> Result<CondValue, IncludeError> { Ok(CondValue::Number(self.0.to_string())) }
    ///     fn cell(&self, _: &ColumnRef) -> Result<String, IncludeError> { Ok(String::new()) }
    /// }
    /// let c = PackCondition::Not(Box::new(PackCondition::Exists { key: "qty".into() }));
    /// assert_eq!(c.evaluate(&One(2)), Ok(false));
    /// ```
    ///
    /// # Errors
    /// [`IncludeError`], see the module documentation.
    pub fn evaluate(&self, cx: &dyn ConditionContext) -> Result<bool, IncludeError> {
        match self {
            Self::All(children) | Self::Any(children) => {
                let all = matches!(self, Self::All(_));
                let mut acc = all;
                let mut failed = false;
                for c in children {
                    match c.evaluate(cx) {
                        Ok(b) => {
                            if all {
                                acc &= b;
                            } else {
                                acc |= b;
                            }
                        }
                        Err(IncludeError) => failed = true,
                    }
                }
                if failed { Err(IncludeError) } else { Ok(acc) }
            }
            Self::Not(c) => c.evaluate(cx).map(|b| !b),
            Self::Exists { key } => Ok(!matches!(cx.value(key)?, CondValue::Empty)),
            Self::NonEmpty(col) => Ok(!cx.cell(col)?.is_empty()),
            Self::Empty(col) => Ok(cx.cell(col)?.is_empty()),
            Self::Compare { op, key, operand } => compare(&cx.value(key)?, *op, operand),
        }
    }
}

fn compare(value: &CondValue, op: CmpOp, operand: &Operand) -> Result<bool, IncludeError> {
    if matches!(value, CondValue::Empty) {
        return Ok(false);
    }
    match op {
        CmpOp::In => {
            let Operand::List(items) = operand else {
                return Err(IncludeError);
            };
            let mut hit = false;
            let mut wrong = false;
            for it in items {
                match equals(value, it) {
                    Some(true) => hit = true,
                    Some(false) => {}
                    None => wrong = true,
                }
            }
            if wrong || matches!(value, CondValue::Bool(_)) {
                // A boolean takes no `in`; a wrong-kind operand anywhere is an error.
                return Err(IncludeError);
            }
            Ok(hit)
        }
        CmpOp::Eq | CmpOp::Ne => {
            let Operand::Scalar(s) = operand else {
                return Err(IncludeError);
            };
            let eq = equals(value, s).ok_or(IncludeError)?;
            Ok(if op == CmpOp::Eq { eq } else { !eq })
        }
        CmpOp::Gt | CmpOp::Ge | CmpOp::Lt | CmpOp::Le => {
            let (CondValue::Number(n), Operand::Scalar(Scalar::Int(i))) = (value, operand) else {
                return Err(IncludeError);
            };
            let ord = cmp_decimal_int(n, *i).ok_or(IncludeError)?;
            Ok(match op {
                CmpOp::Gt => ord == Ordering::Greater,
                CmpOp::Ge => ord != Ordering::Less,
                CmpOp::Lt => ord == Ordering::Less,
                _ => ord != Ordering::Greater,
            })
        }
        CmpOp::Contains | CmpOp::StartsWith | CmpOp::EndsWith => {
            let (CondValue::Text(t), Operand::Scalar(Scalar::Text(o))) = (value, operand) else {
                return Err(IncludeError);
            };
            Ok(match op {
                CmpOp::Contains => t.contains(o.as_str()),
                CmpOp::StartsWith => t.starts_with(o.as_str()),
                _ => t.ends_with(o.as_str()),
            })
        }
    }
}

/// Equality of a typed value and a scalar; `None` when the kinds differ.
fn equals(value: &CondValue, s: &Scalar) -> Option<bool> {
    match (value, s) {
        (CondValue::Text(a), Scalar::Text(b)) => Some(a == b),
        (CondValue::Number(a), Scalar::Int(b)) => cmp_decimal_int(a, *b).map(Ordering::is_eq),
        (CondValue::Bool(a), Scalar::Bool(b)) => Some(a == b),
        _ => None,
    }
}

/// An exact decimal: `0.<digits> x 10^mag`, digits without leading or
/// trailing zeros (empty for zero).
struct Dec {
    neg: bool,
    digits: Vec<u8>,
    mag: i128,
}

fn parse_decimal(s: &str) -> Option<Dec> {
    let (neg, rest) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s),
    };
    let (mantissa, exp) = match rest.find(['e', 'E']) {
        Some(i) => {
            let e = &rest[i + 1..];
            let e = e.strip_prefix('+').unwrap_or(e);
            if e.len() > 15 {
                return None;
            }
            (&rest[..i], e.parse::<i128>().ok()?)
        }
        None => (rest, 0),
    };
    let (int_part, frac_part) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if int_part.is_empty() && frac_part.is_empty() {
        return None;
    }
    let all: Vec<u8> = int_part
        .bytes()
        .chain(frac_part.bytes())
        .map(|b| b.is_ascii_digit().then(|| b - b'0'))
        .collect::<Option<_>>()?;
    let leading = all.iter().take_while(|d| **d == 0).count();
    let trailing = all.iter().rev().take_while(|d| **d == 0).count();
    if leading == all.len() {
        return Some(Dec {
            neg: false,
            digits: Vec::new(),
            mag: 0,
        });
    }
    let digits = all[leading..all.len() - trailing].to_vec();
    let mag =
        i128::try_from(all.len() - leading).ok()? + exp - i128::try_from(frac_part.len()).ok()?;
    Some(Dec { neg, digits, mag })
}

fn cmp_dec(a: &Dec, b: &Dec) -> Ordering {
    match (a.digits.is_empty(), b.digits.is_empty()) {
        (true, true) => return Ordering::Equal,
        (true, false) => {
            return if b.neg {
                Ordering::Greater
            } else {
                Ordering::Less
            };
        }
        (false, true) => {
            return if a.neg {
                Ordering::Less
            } else {
                Ordering::Greater
            };
        }
        _ => {}
    }
    if a.neg != b.neg {
        return if a.neg {
            Ordering::Less
        } else {
            Ordering::Greater
        };
    }
    let by_size = a.mag.cmp(&b.mag).then_with(|| a.digits.cmp(&b.digits));
    if a.neg { by_size.reverse() } else { by_size }
}

/// Compare the exact decimal text `canonical` with an integer.
pub(crate) fn cmp_decimal_int(canonical: &str, n: i64) -> Option<Ordering> {
    let a = parse_decimal(canonical)?;
    let b = parse_decimal(&n.to_string())?;
    Some(cmp_dec(&a, &b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimals_compare_exactly() {
        let c = |a: &str, n: i64| cmp_decimal_int(a, n).unwrap();
        assert_eq!(c("2", 2), Ordering::Equal);
        assert_eq!(c("2.0", 2), Ordering::Equal);
        assert_eq!(c("2.5", 2), Ordering::Greater);
        assert_eq!(c("1.9999999999999999999999", 2), Ordering::Less);
        assert_eq!(c("-0.5", 0), Ordering::Less);
        assert_eq!(c("-0", 0), Ordering::Equal);
        assert_eq!(c("0.0", 0), Ordering::Equal);
        assert_eq!(c("1.5e3", 1500), Ordering::Equal);
        assert_eq!(c("1e2", 99), Ordering::Greater);
        assert_eq!(c("-2.5", -3), Ordering::Greater);
        assert_eq!(c("9223372036854775807.5", i64::MAX), Ordering::Greater);
        assert_eq!(c("-9223372036854775808", i64::MIN), Ordering::Equal);
        assert!(cmp_decimal_int("x", 1).is_none());
        assert!(cmp_decimal_int("1e99999999999999999999", 1).is_none());
    }
}
