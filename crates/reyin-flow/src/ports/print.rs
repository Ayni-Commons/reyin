//! The print port: the one way a flow prints. The adapter over the batch crate is
//! written in the facade; this crate only defines the contract.

use std::fmt;

use serde_json::{Map, Value};

use super::{BatchKey, BoxFuture, payload_cost};
use crate::ids::{Alias, is_ident};
use crate::limits;

/// What the host is asked to print: one template to one printer for a list of rows.
///
/// A `print_label` step is one row with `copies`; a `run_batch` step is many rows with
/// one copy each. `Debug` prints counts and flags, never a value.
#[derive(Clone, PartialEq)]
#[non_exhaustive]
pub struct PrintRequest {
    /// The template alias.
    pub template: Alias,
    /// The printer alias.
    pub printer: Alias,
    /// One object per row: template variable key to value.
    pub rows: Vec<Map<String, Value>>,
    /// Copies of each row, 1 to 100.
    pub copies: u32,
    /// True when any value comes from outside. Starts true; the host must then refuse a
    /// driver that is not safe for unattended text. Private: change it only with
    /// [`PrintRequest::untrusted`].
    untrusted_values: bool,
    /// True when the batch is created but not started. Starts true: a batch starts only
    /// when the engine says so after the caps are checked. Private: change it only with
    /// [`PrintRequest::pending`].
    start_pending: bool,
}

impl PrintRequest {
    /// Builds a request and checks it.
    ///
    /// # Errors
    ///
    /// [`PrintError::Invalid`] or [`PrintError::TooLarge`], see [`PrintRequest::check`].
    pub fn new(
        template: Alias,
        printer: Alias,
        rows: Vec<Map<String, Value>>,
        copies: u32,
    ) -> Result<Self, PrintError> {
        let r = Self {
            template,
            printer,
            rows,
            copies,
            untrusted_values: true,
            start_pending: true,
        };
        r.check()?;
        Ok(r)
    }

    /// Whether any value comes from outside.
    #[must_use]
    pub const fn untrusted_values(&self) -> bool {
        self.untrusted_values
    }

    /// Whether the batch is created but not started.
    #[must_use]
    pub const fn start_pending(&self) -> bool {
        self.start_pending
    }

    /// Sets `untrusted_values`.
    #[must_use]
    pub fn untrusted(mut self, yes: bool) -> Self {
        self.untrusted_values = yes;
        self
    }

    /// Sets `start_pending`.
    #[must_use]
    pub fn pending(mut self, yes: bool) -> Self {
        self.start_pending = yes;
        self
    }

    /// Checks the limits: 1 to [`limits::MAX_PRINT_ROWS`] rows, each with at most
    /// [`limits::MAX_DATA_KEYS`] keys of the variable-key grammar, the values within
    /// [`limits::MAX_PRINT_REQUEST_BYTES`], copies within [`limits::COPIES`]. A port
    /// calls this first, before it copies anything.
    ///
    /// # Errors
    ///
    /// [`PrintError::Invalid`] for rows, keys and copies, [`PrintError::TooLarge`] for
    /// the size.
    pub fn check(&self) -> Result<(), PrintError> {
        if self.rows.is_empty()
            || self.rows.len() > limits::MAX_PRINT_ROWS
            || !limits::COPIES.contains(&i64::from(self.copies))
            || self.labels().is_none()
        {
            return Err(PrintError::Invalid);
        }
        let mut left = limits::MAX_PRINT_REQUEST_BYTES;
        for row in &self.rows {
            if row.len() > limits::MAX_DATA_KEYS
                || !row.keys().all(|k| is_ident(k, limits::MAX_VAR_NAME))
            {
                return Err(PrintError::Invalid);
            }
            let keys: usize = row.keys().map(|k| k.len() + 4).sum();
            left = left.checked_sub(keys).ok_or(PrintError::TooLarge)?;
            for v in row.values() {
                // Each value spends the budget by its own estimate.
                let cost = payload_cost(v, left).ok_or(PrintError::TooLarge)?;
                left -= cost;
            }
        }
        Ok(())
    }

    /// Rows times copies, or `None` on overflow.
    #[must_use]
    pub fn labels(&self) -> Option<u32> {
        u32::try_from(self.rows.len())
            .ok()
            .and_then(|r| r.checked_mul(self.copies))
    }
}

impl fmt::Debug for PrintRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PrintRequest")
            .field("template", &self.template)
            .field("printer", &self.printer)
            .field("rows", &self.rows.len())
            .field("copies", &self.copies)
            .field("untrusted_values", &self.untrusted_values)
            .field("start_pending", &self.start_pending)
            .finish()
    }
}

/// What a request would print, without printing it (also used by dry runs and by the
/// print caps).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PrintPlan {
    /// Rows.
    pub rows: u32,
    /// Labels requested: rows times copies. The caps never use this number alone.
    pub labels: u32,
    /// Physical labels the encoded job will print, counted after encoding and including
    /// any copy count carried inside a printer command (DRV-9). `None` when the driver
    /// cannot say: the engine then refuses the print (a count that is unknown fails
    /// closed).
    pub physical_labels: Option<u32>,
}

impl PrintPlan {
    /// A plan whose physical count is unknown.
    #[must_use]
    pub const fn new(rows: u32, labels: u32) -> Self {
        Self {
            rows,
            labels,
            physical_labels: None,
        }
    }

    /// Sets the physical label count of the encoded job.
    #[must_use]
    pub const fn with_physical_labels(mut self, n: u32) -> Self {
        self.physical_labels = Some(n);
        self
    }
}

/// The state of a batch, as far as a flow cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum BatchState {
    /// Created, not started.
    Pending,
    /// Printing.
    Running,
    /// Every row printed.
    Completed,
    /// Finished with some failed rows.
    CompletedWithFailures,
    /// Stopped by an error.
    Failed,
    /// Cancelled.
    Canceled,
}

impl BatchState {
    /// Whether the state cannot change any more.
    #[must_use]
    pub const fn is_final(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::CompletedWithFailures | Self::Failed | Self::Canceled
        )
    }
}

/// A batch a run created and its last known state.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct BatchRef {
    /// The batch id (at most 128 characters).
    pub batch: String,
    /// The last known state.
    pub final_state: Option<BatchState>,
}

impl BatchRef {
    /// A reference with no known state.
    #[must_use]
    pub fn new(batch: &str) -> Self {
        Self {
            batch: batch.to_owned(),
            final_state: None,
        }
    }
}

/// The answer to `start`.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PrintReceipt {
    /// The batch id.
    pub batch: String,
    /// False when the batch key was already used and the existing batch is returned.
    pub created: bool,
    /// Labels in the batch.
    pub labels: u32,
}

impl PrintReceipt {
    /// A receipt.
    #[must_use]
    pub fn new(batch: &str, created: bool, labels: u32) -> Self {
        Self {
            batch: batch.to_owned(),
            created,
            labels,
        }
    }
}

/// The progress of a batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PrintStatus {
    /// The state.
    pub state: BatchState,
    /// Labels printed.
    pub printed: u32,
    /// Labels failed.
    pub failed: u32,
}

impl PrintStatus {
    /// A status.
    #[must_use]
    pub const fn new(state: BatchState, printed: u32, failed: u32) -> Self {
        Self {
            state,
            printed,
            failed,
        }
    }
}

/// Why the port refused or failed. Fixed sentences: no template value, no record.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PrintError {
    /// The request breaks a limit or a grammar.
    #[error("print request is invalid")]
    Invalid,
    /// The request is larger than the limits.
    #[error("print request is too large")]
    TooLarge,
    /// The template, the printer or the batch does not exist.
    #[error("not found")]
    NotFound,
    /// The driver is not safe for text from outside (`UnsafeDriver`).
    #[error("the printer driver is not safe for unattended data")]
    UnsafeDriver,
    /// The batch key was used before for a different request.
    #[error("batch key already used for a different request")]
    KeyConflict,
    /// The port is busy. Transient.
    #[error("the print port is busy")]
    Busy,
    /// The port cannot answer now (a printer offline, a store locked). Transient.
    #[error("the print port is temporarily unavailable")]
    Unavailable,
    /// The host runs without a batch service, so nothing can print. Permanent until the
    /// configuration changes.
    #[error("batch printing is off: set [batch] enabled = true in the daemon configuration")]
    Disabled,
    /// The port does not implement this call (a default body).
    #[error("not supported by this print port")]
    Unsupported,
    /// The template holds a raw printer-command element, or the job is a raw job: no
    /// automation print path accepts either (the driver answers `E_UNSUPPORTED_OPTION`).
    #[error("a raw printer-command element is not allowed in automation")]
    RawElement,
    /// A key of the request is not a variable the template takes: it is not declared, or
    /// it is a variable the engine fills itself (a counter) or a flow cannot feed (a QR code).
    #[error("a key of the print request is not a variable this template takes")]
    UnknownVariable,
}

impl PrintError {
    /// Whether asking again later can succeed. A transient error never makes a step or
    /// a batch fail for good: the engine retries it.
    #[must_use]
    pub const fn is_transient(&self) -> bool {
        matches!(self, Self::Busy | Self::Unavailable)
    }
}

/// The way a flow prints. The facade implements it over the batch crate.
pub trait PrintPort: Send + Sync {
    /// Checks a request and says what it would print; creates nothing.
    fn plan<'a>(&'a self, req: PrintRequest) -> BoxFuture<'a, Result<PrintPlan, PrintError>>;

    /// Creates the batch (and starts it unless `req.start_pending`). `key` is the batch
    /// idempotency key: a repeated key with the same request returns the existing batch
    /// (`created: false`), a repeated key with a different request is
    /// [`PrintError::KeyConflict`], so a retry after a timeout never prints twice.
    fn start<'a>(
        &'a self,
        req: PrintRequest,
        key: &'a BatchKey,
    ) -> BoxFuture<'a, Result<PrintReceipt, PrintError>>;

    /// The progress of a batch the port made.
    fn status<'a>(&'a self, r: &'a PrintReceipt) -> BoxFuture<'a, Result<PrintStatus, PrintError>>;

    /// Starts a batch created pending. The default refuses.
    fn release<'a>(
        &'a self,
        r: &'a PrintReceipt,
    ) -> BoxFuture<'a, Result<PrintStatus, PrintError>> {
        let _ = r;
        Box::pin(async { Err(PrintError::Unsupported) })
    }
}
