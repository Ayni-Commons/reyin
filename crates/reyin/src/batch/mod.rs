//! Batch printing in process: planning, the runner, the journal adapters, label packs and the
//! queue, re-exported from `reyin-batch` (feature `batch`).
//!
//! Planning, the runner, the journal adapters, label packs and the queue are not wrapped:
//! every such item is the `reyin-batch` item itself, so the documentation of that crate
//! applies. What this module adds is [`PackService`] (label packs and the queue, with a
//! blocking handle `reyin::blocking::BlockingPackService`), the journal row state under the
//! name [`JournalRowState`] (the glob below brings in the batch layer's own `RowState`) with
//! [`failed_rows_filter`], and [`BatchService`]: the engine-backed service that plans,
//! starts and controls batches in process, recovers them (paused, never resumed) after a
//! restart and reports changes as bounded, lossy [`BatchEvent`]s. The blocking handle is
//! `reyin::blocking::BlockingBatchService` (features `blocking` and `batch`).
//!
//! # Origin rule
//!
//! The facade never depends on or re-exports `reyin-local-origin`, so no proof type is named
//! here. Every plan and run built through the library is unattended
//! (`ValueSource::unattended()`). A person-start is a [`LocalUser`] that the host passes in by
//! reference; one can be built only from the engine's `LocalUserStart`, which only the editor
//! and the command line can mint. The service decides what a person-start covers: its origin
//! is `Copy` and serves any number of plans, but the start takes it into a `FnOnce` hook, so it
//! authorizes one batch start (see [`BatchService::start_plan_with`]).
//!
//! ```
//! use reyin::batch::{BatchId, BatchState};
//!
//! let id = BatchId::new();
//! assert_ne!(id.to_string(), "");
//! assert_ne!(BatchState::Completed, BatchState::CompletedWithFailures);
//! ```

mod events;
mod pack_service;
mod service;

pub use events::{BatchEvent, BatchEvents, EVENT_QUEUE, MAX_EVENT_QUEUE, MAX_SUBSCRIBERS};
pub use pack_service::{
    KEEP_FINISHED, PackRunStatus, PackService, PackSettings, PackSnapshot, RESYNC_RETRY,
    StartedPack, SupplyRefused,
};
pub use reyin_batch::*;
pub use reyin_core::batch_log::{
    BatchKind, BatchRecord, BatchRowRecord, RowFilter, RowState as JournalRowState,
};
pub use service::{
    BatchService, BatchSnapshot, BatchStatus, DEFAULT_TICK, MAX_ROW_PAGE, MIN_TICK,
    RecoverySummary, Settings, StartedBatch,
};

/// A filter for the journal rows that failed or whose outcome is unknown, paged by `from_row`
/// (the last row number seen plus one). Pass it to `BatchService::rows`; the engine filters,
/// so a host does not scan pages.
///
/// # Errors
/// `InvalidSpec` (field `limit`) for a limit outside 1 to [`MAX_ROW_PAGE`].
///
/// ```
/// use reyin::batch::{JournalRowState, MAX_ROW_PAGE, failed_rows_filter};
///
/// let f = failed_rows_filter(None, 50)?;
/// assert_eq!(f.states, [JournalRowState::Failed, JournalRowState::Interrupted]);
/// assert!(failed_rows_filter(None, 0).is_err());
/// assert!(failed_rows_filter(None, MAX_ROW_PAGE + 1).is_err());
/// # Ok::<(), reyin::batch::BatchError>(())
/// ```
pub fn failed_rows_filter(from_row: Option<u32>, limit: u32) -> Result<RowFilter, BatchError> {
    if limit == 0 || limit > MAX_ROW_PAGE {
        return Err(BatchError::InvalidSpec { field: "limit" });
    }
    Ok(RowFilter {
        states: vec![JournalRowState::Failed, JournalRowState::Interrupted],
        from_row,
        limit,
    })
}
