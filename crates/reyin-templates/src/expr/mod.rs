//! The `{{…}}` expression language: parsing, evaluation and built-in functions.
//!
//! The grammar is defined in `docs/standards/reyin-file-formats.md`; evaluation is
//! limited in output size, steps and block depth.

mod datefmt;
mod eval;
mod funcs;
mod numfmt;
mod parse;
mod rules;

pub(crate) use datefmt::{check_date_pattern, format_date};
pub(crate) use eval::{EvalError, Limits, Piece, eval_print_if, eval_template};
pub(crate) use funcs::arity;
pub(crate) use numfmt::{
    MAX_PAD_WIDTH, check_number_pattern, format_number, parse_number_literal, to_bounded_usize,
};
pub(crate) use parse::{Arg, ExprParseError, Node, Seg, Template, parse_print_if, parse_template};
pub(crate) use rules::{apply_offset, attach_local, eval_date_element, eval_date_rule};

/// Maximum output of one expression-bearing field (64 KiB).
pub(crate) const MAX_FIELD_OUTPUT: usize = 64 * 1024;

/// Maximum evaluation steps per field.
pub(crate) const MAX_EVAL_STEPS: usize = 10_000;

/// Maximum `#if`/`#unless` block nesting.
pub(crate) const MAX_BLOCK_DEPTH: usize = 8;
