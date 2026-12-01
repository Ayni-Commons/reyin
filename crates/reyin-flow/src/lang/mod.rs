//! The flow language: paths, conditions and interpolation, as pure evaluators.
//!
//! Nothing here performs input or output, reads the clock or keeps state. The same
//! definition, event and context always give the same result (the same inputs give the same step order and results). The evaluators read
//! values through [`Context`]; [`EvalContext`] is the context of a run.
//!
//! * [`evaluate`]: the `when` conditions.
//! * [`interpolate`], [`resolve_params`], [`resolve_mapping_row`]: `{{ path }}` in step
//!   parameters, including the deferred rule for `run_batch.mapping`.
//! * [`render_target`], [`percent_encode`], [`check_final_path`]: the run-time encoding of
//!   request paths and queries and the re-check of the final address.
//!
//! Every error is an [`EvalError`] with a fixed sentence; no error repeats a value.

mod condition;
mod context;
mod decimal;
mod error;
mod interpolate;
mod url;

pub use condition::evaluate;
pub use context::{
    Context, Datum, EvalContext, MAX_RUN_VARS, MAX_STEP_OUTPUT_BYTES, MAX_VALUE_DEPTH,
    MAX_VAR_BYTES, RunFacts, TriggerFacts, navigate,
};
pub use error::EvalError;
pub use interpolate::{
    MAX_RESULT_BYTES, MAX_STEP_BYTES, ResolvedParams, interpolate, interpolate_text,
    resolve_mapping_row, resolve_params,
};
pub use url::{RequestTarget, check_final_path, encoded_len, percent_encode, render_target};
