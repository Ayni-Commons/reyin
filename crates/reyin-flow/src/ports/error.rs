//! The error of the stores.

/// A store failure. The messages are fixed sentences: no id, key, payload or secret is
/// ever put in one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StoreError {
    /// An argument is outside its limits or its grammar. `what` names the argument class
    /// (a fixed word), never the value.
    #[error("invalid argument: {what}")]
    Invalid {
        /// The kind of argument.
        what: &'static str,
    },
    /// The flow, run or revision does not exist.
    #[error("not found")]
    NotFound,
    /// The call conflicts with the stored state (an existing id, an older revision, a
    /// run already finished).
    #[error("conflicts with the stored state")]
    Conflict,
    /// The store is at its size limit; prune and try again.
    #[error("the store is full")]
    Full,
    /// The store cannot answer now (locked, busy, I/O error). Transient.
    #[error("the store is temporarily unavailable")]
    Unavailable,
    /// The stored data is not what was written. Not transient.
    #[error("the stored data is damaged")]
    Corrupt,
    /// The store does not implement this call (a default body).
    #[error("not supported by this store")]
    Unsupported,
}

impl StoreError {
    /// Whether trying the same call again later can succeed. A caller must retry a
    /// transient error and never turn it into the final failure of a run or delivery.
    #[must_use]
    pub const fn is_transient(&self) -> bool {
        matches!(self, Self::Unavailable)
    }
}
