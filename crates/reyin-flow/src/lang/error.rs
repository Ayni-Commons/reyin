//! The error of the language evaluators.
//!
//! Every variant is a fixed sentence. An error never carries a value from the payload,
//! a variable, a step output, a default or a template, so a hostile or credential-like
//! value cannot reach a log, a history row or a message through it.

/// Why a condition, a path or a placeholder could not be evaluated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[non_exhaustive]
pub enum EvalError {
    /// A placeholder read a missing or null value and had no `??` default. Not retryable.
    #[error("missing_value: a placeholder has no value")]
    MissingValue,
    /// A placeholder inside longer text (or in a mapping) read an object or an array.
    #[error("not_scalar: a placeholder value is not a scalar")]
    NotScalar,
    /// A result would exceed a size limit; nothing was built.
    #[error("value_too_large: the result exceeds a size limit")]
    TooLarge,
    /// A value, a condition or a template is nested or numerous beyond the limits.
    #[error("too_complex: the input exceeds a nesting or count limit")]
    TooComplex,
    /// A value or a template is not well formed (a bad placeholder, a bad path).
    #[error("bad_template: the template is not well formed")]
    BadTemplate,
    /// A comparison met a value or an operand of the wrong kind (the same case as the pack
    /// evaluator's include error: the result is an error, never silently false).
    #[error("wrong_kind: the condition cannot be evaluated on this data")]
    WrongKind,
    /// The request path or query broke a path rule after encoding. Not retryable.
    #[error("policy: the request path or query is not allowed")]
    Policy,
}

impl EvalError {
    /// A stable short code for history and logs.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::MissingValue => "missing_value",
            Self::NotScalar => "not_scalar",
            Self::TooLarge => "value_too_large",
            Self::TooComplex => "too_complex",
            Self::BadTemplate => "bad_template",
            Self::WrongKind => "wrong_kind",
            Self::Policy => "policy",
        }
    }

    /// Whether a retry could succeed. No evaluation error is retryable: the same inputs
    /// give the same error (the run is deterministic).
    #[must_use]
    pub const fn retryable(self) -> bool {
        false
    }
}
