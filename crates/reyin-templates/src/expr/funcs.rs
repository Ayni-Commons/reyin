//! The built-in expression functions (see `docs/standards/reyin-file-formats.md`).
//!
//! Every function validates its argument count and types, and its output contributes to
//! the field's running output limit. Function names are ASCII; message text never
//! contains argument values.

use rust_decimal::Decimal;

use crate::RenderContext;
use crate::expr::{MAX_PAD_WIDTH, format_date, format_number, parse_number_literal};
use crate::value::Value;

use super::EvalError;

/// Arity of a known function: (minimum, maximum) argument counts.
pub(crate) fn arity(func: &str) -> Option<(usize, usize)> {
    let a = match func {
        "upper" | "lower" | "trim" => (1, 1),
        "pad" => (3, 3),
        "date" | "number" | "default" | "truncate" => (2, 2),
        "concat" => (1, 32),
        _ => return None,
    };
    Some(a)
}

/// Call a built-in function with evaluated arguments.
pub(crate) fn call(func: &str, args: &[Value], ctx: &RenderContext) -> Result<Value, EvalError> {
    let Some((min, max)) = arity(func) else {
        return Err(EvalError::msg(format!("unknown function `{func}`")));
    };
    if args.len() < min || args.len() > max {
        return Err(EvalError::msg(format!(
            "`{func}` expects {desc}, got {got}",
            desc = arity_desc(min, max),
            got = args.len()
        )));
    }
    match func {
        "upper" => Ok(Value::Text(args[0].text().to_uppercase())),
        "lower" => Ok(Value::Text(args[0].text().to_lowercase())),
        "trim" => Ok(Value::Text(args[0].text().trim().to_string())),
        "pad" => pad(&args[0], &args[1], &args[2]),
        "date" => date_fn(&args[0], &args[1], ctx),
        "number" => number_fn(&args[0], &args[1]),
        "default" => default_fn(&args[0], &args[1]),
        "truncate" => truncate(&args[0], &args[1]),
        "concat" => Ok(Value::Text(
            args.iter().map(|v| v.text().into_owned()).collect(),
        )),
        _ => unreachable!("arity checked above"),
    }
}

fn arity_desc(min: usize, max: usize) -> String {
    if min == max {
        format!("{min} argument(s)")
    } else {
        format!("{min}..{max} arguments")
    }
}

fn as_width(v: &Value, func: &str, arg: &str) -> Result<usize, EvalError> {
    let Value::Num(n) = v else {
        return Err(EvalError::msg(format!(
            "argument `{arg}` of `{func}` must be a number"
        )));
    };
    if *n < Decimal::ZERO {
        return Err(EvalError::msg(format!(
            "argument `{arg}` of `{func}` must not be negative"
        )));
    }
    crate::expr::to_bounded_usize(n, MAX_PAD_WIDTH).ok_or_else(|| {
        EvalError::msg(format!(
            "argument `{arg}` of `{func}` must be a number between 0 and {MAX_PAD_WIDTH}"
        ))
    })
}

fn pad(value: &Value, width: &Value, fill: &Value) -> Result<Value, EvalError> {
    let width = as_width(width, "pad", "width")?;
    let s = value.text();
    let fill = fill.text();
    let Some(fill_char) = fill.chars().next() else {
        return Err(EvalError::msg("argument `fill` of `pad` must not be empty"));
    };
    let len = s.chars().count();
    if len >= width {
        return Ok(Value::Text(s.into_owned()));
    }
    let mut out = String::with_capacity(width);
    for _ in len..width {
        out.push(fill_char);
    }
    out.push_str(&s);
    Ok(Value::Text(out))
}

fn date_fn(value: &Value, pattern: &Value, ctx: &RenderContext) -> Result<Value, EvalError> {
    let Value::Date(dt) = value else {
        return Err(EvalError::msg(
            "argument `value` of `date` must be a date variable",
        ));
    };
    let pattern = pattern.text();
    let formatted = format_date(&pattern, *dt, &ctx.locale).map_err(EvalError::msg)?;
    Ok(Value::Text(formatted))
}

fn number_fn(value: &Value, pattern: &Value) -> Result<Value, EvalError> {
    let n = match value {
        Value::Num(n) => *n,
        other => {
            let s = other.text();
            let Some(n) = parse_number_literal(&s) else {
                return Err(EvalError::msg(
                    "argument `value` of `number` must be a number",
                ));
            };
            n
        }
    };
    let pattern = pattern.text();
    let formatted = format_number(n, &pattern).map_err(EvalError::msg)?;
    Ok(Value::Text(formatted))
}

fn default_fn(value: &Value, fallback: &Value) -> Result<Value, EvalError> {
    let s = value.text();
    if s.is_empty() {
        Ok(Value::Text(fallback.text().into_owned()))
    } else {
        Ok(Value::Text(s.into_owned()))
    }
}

fn truncate(value: &Value, n: &Value) -> Result<Value, EvalError> {
    let max = as_width(n, "truncate", "n")?;
    let s = value.text();
    let truncated: String = s.chars().take(max).collect();
    Ok(Value::Text(truncated))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn text(s: &str) -> Value {
        Value::Text(s.to_string())
    }

    fn num(n: i64) -> Value {
        Value::Num(n.into())
    }

    #[test]
    fn arity_table() {
        assert_eq!(arity("upper"), Some((1, 1)));
        assert_eq!(arity("concat"), Some((1, 32)));
        assert_eq!(arity("nope"), None);
    }

    #[test]
    fn unknown_function() {
        let err = call("nope", &[], &RenderContext::fixed()).unwrap_err();
        assert!(matches!(err, EvalError::Msg(_)), "{err}");
    }

    #[test]
    fn case_and_trim() {
        let ctx = RenderContext::fixed();
        assert_eq!(call("upper", &[text("açãO")], &ctx).unwrap(), text("AÇÃO"));
        assert_eq!(call("lower", &[text("AÇÃO")], &ctx).unwrap(), text("ação"));
        assert_eq!(call("trim", &[text("  x ")], &ctx).unwrap(), text("x"));
    }

    #[test]
    fn pad_left() {
        let ctx = RenderContext::fixed();
        assert_eq!(
            call("pad", &[num(42), num(6), text("0")], &ctx).unwrap(),
            text("000042")
        );
        // Wider than the width: unchanged.
        assert_eq!(
            call("pad", &[num(1234567), num(3), text("0")], &ctx).unwrap(),
            text("1234567")
        );
        // Unicode fill char.
        assert_eq!(
            call("pad", &[text("ab"), num(4), text("·")], &ctx).unwrap(),
            text("··ab")
        );
    }

    #[test]
    fn pad_rejects_empty_fill_and_negative_width() {
        let ctx = RenderContext::fixed();
        assert!(call("pad", &[num(1), num(3), text("")], &ctx).is_err());
        assert!(call("pad", &[num(1), text("3"), text("0")], &ctx).is_err());
    }

    #[test]
    fn default_picks_fallback_for_empty() {
        let ctx = RenderContext::fixed();
        assert_eq!(
            call("default", &[text(""), text("-")], &ctx).unwrap(),
            text("-")
        );
        assert_eq!(
            call("default", &[text("v"), text("-")], &ctx).unwrap(),
            text("v")
        );
    }

    #[test]
    fn truncate_is_char_safe() {
        let ctx = RenderContext::fixed();
        assert_eq!(
            call("truncate", &[text("açaí"), num(3)], &ctx).unwrap(),
            text("aça")
        );
        assert_eq!(
            call("truncate", &[text("açaí"), num(0)], &ctx).unwrap(),
            text("")
        );
    }

    #[test]
    fn concat_joins() {
        let ctx = RenderContext::fixed();
        assert_eq!(
            call("concat", &[text("a"), text(" "), text("b")], &ctx).unwrap(),
            text("a b")
        );
    }

    #[test]
    fn too_many_args() {
        let ctx = RenderContext::fixed();
        let many: Vec<Value> = (0..33).map(|_| text("x")).collect();
        assert!(call("concat", &many, &ctx).is_err());
    }
}
