//! Evaluation of parsed templates against a record's values.

use crate::RenderContext;
use crate::value::Value;

use std::ops::Range;

use super::parse::SegSpan;
use super::{Arg, Node, Seg, Template, funcs};
use super::{MAX_EVAL_STEPS, MAX_FIELD_OUTPUT};

/// Why evaluation failed (the message never contains values).
#[derive(Debug, thiserror::Error)]
pub(crate) enum EvalError {
    /// An output or step limit was hit; carries the limit name and value.
    #[error("{0}")]
    Limit(String),
    /// Any other failure (unknown variable or function, bad argument type, …).
    #[error("{0}")]
    Msg(String),
}

impl EvalError {
    pub(crate) fn msg(s: impl Into<String>) -> Self {
        EvalError::Msg(s.into())
    }
}

/// Running evaluation limits for one field.
#[derive(Debug, Default)]
pub(crate) struct Limits {
    steps: usize,
    out: usize,
}

impl Limits {
    /// A fresh limit counter for one field.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    fn step(&mut self) -> Result<(), EvalError> {
        self.steps += 1;
        if self.steps > MAX_EVAL_STEPS {
            return Err(EvalError::Limit(format!(
                "evaluation exceeded {MAX_EVAL_STEPS} steps"
            )));
        }
        Ok(())
    }

    fn push(&mut self, s: &str) -> Result<(), EvalError> {
        self.out = self
            .out
            .checked_add(s.len())
            .ok_or_else(|| EvalError::Limit("output size overflow".into()))?;
        if self.out > MAX_FIELD_OUTPUT {
            return Err(EvalError::Limit(format!(
                "output exceeds {MAX_FIELD_OUTPUT} bytes"
            )));
        }
        Ok(())
    }
}

/// One stretch of evaluated output and the stretch of the template text it came
/// from, both as byte ranges on `char` boundaries. Pieces are reported in order,
/// and both ranges only move forward from one piece to the next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Piece {
    /// Where the piece sits in the template text: the literal text itself, or the
    /// whole `{{…}}` tag of an expression.
    pub src: Range<usize>,
    /// Where its output sits in the evaluated text (never empty).
    pub out: Range<usize>,
    /// Whether the output is the source text, character for character. Otherwise
    /// the output is the value of an expression.
    pub literal: bool,
}

/// Evaluate a parsed text template, appending to `out`.
///
/// With `pieces`, also report where each part of the output came from. Text that
/// produces nothing (an empty value, a block that is not taken, the block tags
/// themselves) has no piece. `out` must then start empty, so the output ranges
/// are positions in the whole evaluated text.
pub(crate) fn eval_template(
    tpl: &Template,
    env: &std::collections::BTreeMap<String, Value>,
    ctx: &RenderContext,
    limits: &mut Limits,
    out: &mut String,
    mut pieces: Option<&mut Vec<Piece>>,
) -> Result<(), EvalError> {
    for (i, seg) in tpl.segs.iter().enumerate() {
        let from = out.len();
        match seg {
            Seg::Text(t) => {
                limits.push(t)?;
                out.push_str(t);
            }
            Seg::Expr(node) => {
                let v = eval_node(node, env, ctx, limits)?;
                let s = v.text();
                limits.push(&s)?;
                out.push_str(&s);
            }
            Seg::Block { unless, cond, body } => {
                let show = eval_node(cond, env, ctx, limits)?.truthy() != *unless;
                if show {
                    eval_template(body, env, ctx, limits, out, pieces.as_deref_mut())?;
                }
                continue;
            }
        }
        if let Some(pieces) = pieces.as_deref_mut()
            && out.len() > from
        {
            let (src, literal) = match tpl.spans.get(i) {
                Some(SegSpan::Text(src)) => (src.clone(), true),
                Some(SegSpan::Expr(src)) => (src.clone(), false),
                // The parser pushes a span with every segment, so this is not
                // reachable; an empty source range makes the caller refuse the
                // mapping instead of guessing.
                Some(SegSpan::Block { .. }) | None => {
                    debug_assert!(false, "a text or expression segment without its span");
                    (0..0, false)
                }
            };
            pieces.push(Piece {
                src,
                out: from..out.len(),
                literal,
            });
        }
    }
    Ok(())
}

/// Evaluate a `print_if` expression: true when the value is truthy.
pub(crate) fn eval_print_if(
    node: &Node,
    env: &std::collections::BTreeMap<String, Value>,
    ctx: &RenderContext,
) -> Result<bool, EvalError> {
    let mut limits = Limits::new();
    eval_node(node, env, ctx, &mut limits).map(|v| v.truthy())
}

fn eval_arg(
    arg: &Arg,
    env: &std::collections::BTreeMap<String, Value>,
    ctx: &RenderContext,
    limits: &mut Limits,
) -> Result<Value, EvalError> {
    match arg {
        Arg::Var(name) => eval_node(&Node::Var(name.clone()), env, ctx, limits),
        Arg::Str(s) => Ok(Value::Text(s.clone())),
        Arg::Num(n) => Ok(Value::Num(*n)),
    }
}

fn eval_node(
    node: &Node,
    env: &std::collections::BTreeMap<String, Value>,
    ctx: &RenderContext,
    limits: &mut Limits,
) -> Result<Value, EvalError> {
    limits.step()?;
    match node {
        Node::Var(name) => env
            .get(name)
            .cloned()
            .ok_or_else(|| EvalError::msg(format!("unknown variable `{name}`"))),
        Node::Call { func, args } => {
            let mut vals = Vec::with_capacity(args.len());
            for a in args {
                vals.push(eval_arg(a, env, ctx, limits)?);
            }
            funcs::call(func, &vals, ctx)
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::expr::parse_template;

    fn env(pairs: &[(&str, Value)]) -> std::collections::BTreeMap<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    fn run(
        tpl: &str,
        env: &std::collections::BTreeMap<String, Value>,
    ) -> Result<String, EvalError> {
        let parsed = parse_template(tpl).unwrap();
        let mut out = String::new();
        let mut limits = Limits::new();
        let ctx = RenderContext::fixed();
        eval_template(&parsed, env, &ctx, &mut limits, &mut out, None)?;
        Ok(out)
    }

    fn pieces(tpl: &str, env: &std::collections::BTreeMap<String, Value>) -> (String, Vec<Piece>) {
        let parsed = parse_template(tpl).unwrap();
        let mut out = String::new();
        let mut limits = Limits::new();
        let mut pieces = Vec::new();
        let ctx = RenderContext::fixed();
        eval_template(&parsed, env, &ctx, &mut limits, &mut out, Some(&mut pieces)).unwrap();
        (out, pieces)
    }

    fn piece(src: Range<usize>, out: Range<usize>, literal: bool) -> Piece {
        Piece { src, out, literal }
    }

    #[test]
    fn pieces_map_source_to_output() {
        let e = env(&[
            ("name", Value::Text("Zoë".into())),
            ("none", Value::Text(String::new())),
            ("on", Value::Bool(true)),
            ("off", Value::Bool(false)),
        ]);
        // Literal text and a value: "Zoë" is four bytes.
        let (out, got) = pieces("Hi {{name}}!", &e);
        assert_eq!(out, "Hi Zoë!");
        assert_eq!(
            got,
            vec![
                piece(0..3, 0..3, true),
                piece(3..11, 3..7, false),
                piece(11..12, 7..8, true),
            ]
        );
        // An empty value has no piece.
        let (out, got) = pieces("a{{none}}b", &e);
        assert_eq!(out, "ab");
        assert_eq!(got, vec![piece(0..1, 0..1, true), piece(9..10, 1..2, true)]);
        // A block that is taken reports its body; its tags produce nothing.
        let (out, got) = pieces("{{#if on}}x{{name}}{{/if}}y", &e);
        assert_eq!(out, "xZoëy");
        assert_eq!(
            got,
            vec![
                piece(10..11, 0..1, true),
                piece(11..19, 1..5, false),
                piece(26..27, 5..6, true),
            ]
        );
        // A block that is not taken disappears.
        let (out, got) = pieces("{{#if off}}x{{name}}{{/if}}y", &e);
        assert_eq!(out, "y");
        assert_eq!(got, vec![piece(27..28, 0..1, true)]);
    }

    #[test]
    fn plain_text_passthrough() {
        assert_eq!(run("hello", &env(&[])).unwrap(), "hello");
    }

    #[test]
    fn var_substitution() {
        let e = env(&[("name", Value::Text("Reyin".into()))]);
        assert_eq!(run("Hi {{name}}!", &e).unwrap(), "Hi Reyin!");
    }

    #[test]
    fn missing_var_is_error() {
        assert!(run("{{nope}}", &env(&[])).is_err());
    }

    #[test]
    fn if_block_truthiness() {
        let e = env(&[("fragile", Value::Bool(true))]);
        assert_eq!(run("{{#if fragile}}F{{/if}}", &e).unwrap(), "F");
        let e2 = env(&[("fragile", Value::Bool(false))]);
        assert_eq!(run("{{#if fragile}}F{{/if}}", &e2).unwrap(), "");
        assert_eq!(run("{{#unless fragile}}F{{/unless}}", &e2).unwrap(), "F");
    }

    #[test]
    fn empty_string_is_false() {
        let e = env(&[("x", Value::Text(String::new()))]);
        assert_eq!(run("{{#if x}}F{{/if}}", &e).unwrap(), "");
    }

    #[test]
    fn output_limit() {
        let big = "x".repeat(100_000);
        let e = env(&[("big", Value::Text(big))]);
        let err = run("{{big}}", &e).unwrap_err();
        assert!(matches!(err, EvalError::Limit(_)), "{err}");
    }

    #[test]
    fn step_limit() {
        let mut tpl = String::new();
        for _ in 0..(MAX_EVAL_STEPS + 5) {
            tpl.push_str("{{a}}");
        }
        let e = env(&[("a", Value::Text("a".into()))]);
        let err = run(&tpl, &e).unwrap_err();
        assert!(matches!(err, EvalError::Limit(_)), "{err}");
    }
}
