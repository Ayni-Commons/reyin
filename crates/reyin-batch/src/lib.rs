//! Batch printing for Reyin: one label template, one label per table row.
//!
//! This is layer 2 (batch) of the batch automation design. This first slice holds
//! the crate's base: the input types ([`BatchSpec`], [`TemplateRef`], [`RowRange`],
//! [`BatchConfig`]), the error type ([`BatchError`]), the limits ([`limits`]) and the
//! pure planner that turns a selection of rows into ordered chunks ([`plan_chunks`]).
//! The second slice adds the state machines: [`BatchState`] with [`BatchOp`], [`RowState`]
//! with [`RowOp`], and [`reconcile_chunk`], which derives a chunk's rows from its core
//! job. All three are pure and have no clock, store or printer behind them.
//!
//! The third slice adds planning ([`plan_batch`]): per-row pre-validation, the control
//! character policy, the text-only [`Preview`], the untrusted-values gates (driver and raw
//! printer-command elements) and the physical label count. It reaches core only through
//! the small [`PlanHost`] trait, whose defaults fail closed.
//!
//! The fourth slice adds the [`Runner`]: windowed chunk submission that sends each chunk at
//! most once, pause, cancel, resume and recovery after a restart. It reaches core and the
//! journal only through the [`RunnerHost`] and [`RunnerStore`] traits (the adapters are a
//! later package); the `testing` module (feature `test-util`) has in-memory doubles.
//!
//! With the feature `core` the crate also has the adapters over `reyin-core`: `CorePlanHost`,
//! `CoreRunnerHost` and `CoreStore` (the sixth slice).
//!
//! The seventh slice adds [`Runner::retry_failed`] (failed rows go into new chunks, within an
//! attempt cap), [`Runner::resolve_interrupted`] (a person's explicit [`ResumeFrom`] choice for
//! a job that waits on a doubtful label: **a label can print twice**, see [`ResumeFrom`]),
//! `CoreStore::load_batch` (reload a finished batch to retry it after a restart) and the
//! retention step `CoreStore::prune`. Retry never reads a secret batch's values from disk.
//!
//! With the feature `core` the crate also runs label packs: `pack_run` starts a pack run (one
//! journal batch of kind pack over several printers, a window per printer, restart from its
//! stored snapshot, retry, and the secret rules of key packs) and `queue` is the print queue
//! over held label jobs and pack runs.
//!
//! Planning has no side effects: it writes nothing and sends nothing to a printer.
//!
//! # QR and barcode content
//!
//! `QR-CONTENT-BUYER-CHOSEN`: the content of QR codes and barcodes is chosen by whoever
//! supplied the data. A buyer can place a link or a hostile string in a code. Reyin limits only
//! their length and character set, never their meaning, and it does not look at where a link
//! points. Whoever scans a printed label trusts the person who filled the data, not Reyin. The
//! batch guide and the preview step carry the same notice (BAT-77).
//!
//! # Limits of the per-row symbol check
//!
//! Planning refuses a row whose text runs over its QR code (`E_QR_VERIFY_FAILED`), before any
//! chunk exists. The check runs on that row's own layout at the plan's pinned render time. A
//! value known only at print time (a counter that grows wider, for example) can still fail the
//! symbol check there, and that fails the whole chunk job, never printing a wrong label. Each
//! checked row composes one label raster on the planning task, so a template with a QR code costs
//! about a raster of the label per row.
//!
//! # Scale and soak
//!
//! A batch holds at most 100,000 rows and 1,000,000 labels ([`limits`]); the plan peak must
//! stay under 512 MiB (BAT-20, BAT-34, V-F1-11). The heavy tests are `#[ignore]`d so the
//! normal run stays fast; run them, one at a time, with:
//!
//! ```text
//! cargo test -p reyin-batch --all-features --test scale -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! They use a counting global allocator (`reyin-alloc-probe`): the peak is the most live heap
//! bytes the whole test process held, the caller's input records included. It is a heap figure;
//! the resident set (`/usr/bin/time -l`, `maximum resident set size`) is larger because the
//! allocator keeps freed pages. Measured on a laptop (Apple silicon, macOS), debug build, on
//! 2026-11-19:
//!
//! | Test | Peak heap | Resident set | Time |
//! |------|-----------|--------------|------|
//! | `hundred_thousand_rows`: 100,000 rows x 10 copies = 1,000,000 labels, plan, then the runner on the in-memory doubles | plan 85.6 MiB (input records alone 85.6 MiB, the plan itself holds 65.4 MiB after planning), run 128.5 MiB (the double keeps a 1,000,000-entry log of printed labels) | 170 MB | 53 s |
//! | `core_journal_hundred_thousand_rows`: 100,000 rows planned against a real core, written to the journal and spool, restarted, recovered, resumed | plan 103.0 MiB, start 96.9 MiB, recover 114.6 MiB, resumed 192.4 MiB | 210 MB | about 400 s |
//! | `soak_many_batches_does_not_grow`: 600 batches of 40 rows x 3 copies | live heap flat, 0 bytes of growth between batch 50 and 600 (the absolute value depends on what the process held before: 4,481 bytes when the soak runs alone, about 7.7 MB after the scale tests) | none | 5 s |
//! | `soak_restarts_do_not_leak`: 40 restarts of a real core, 30 rows x 2 copies each | live heap 8,795,273 bytes after 5 restarts, 8,799,810 after 39 (growth about 4.5 KB over 35 restarts); running tasks 2 and 2; open files 10 and 10 | none | 50 s |
//!
//! All four are far inside the 512 MiB ceiling (the largest peak is 192.4 MiB, 38 percent of it).
//! In a debug build the 10 second wall-time budget of a plan is not enough for 100,000 rows
//! planned against a real core (it took several minutes; the in-memory host planned in
//! seconds), so the core test gives the plan a longer budget; a release build was not
//! measured.
//!
//! The soak tests run 600 batches through the runner and 40 process restarts of a real core
//! (recover, finish the last life's batch, start a new one and drop it before its first chunk), and assert
//! that live heap, running tasks and open files do not grow after a warm-up, and that every
//! label of every batch printed once.
//!
//! The rules the planner follows:
//!
//! * Rows are identified by `row_no`, the 1-based position among the data rows,
//!   counted before any filtering (a [`RowRange`] uses the same numbers).
//! * A chunk is one core job of at most 1000 **physical labels** (`rows x copies`),
//!   so `rows_per_chunk = min(chunk_size, floor(1000 / copies))`; a chunk also holds
//!   at most 4 MiB of serialized records.
//! * Chunks keep the input order; invalid rows leave gaps and are never reordered.
//! * Every limit is checked on counts before any collection is allocated.
//! * [`BatchSpec`] has no time zone and no locale: plan and print both use the fixed
//!   context (UTC, locale `en`) with one pinned render time.
//!
//! ```
//! use reyin_batch::{plan_chunks, PlannedRow};
//!
//! // Ten rows, 3 copies each: floor(1000 / 3) = 333 rows would fit, chunk_size 4 wins.
//! let rows: Vec<PlannedRow> = (1..=10).map(|n| PlannedRow::new(n, 20)).collect();
//! let chunks = plan_chunks(&rows, 3, 4)?;
//! assert_eq!(chunks.len(), 3);
//! assert_eq!(chunks[0].labels, 12);
//! assert_eq!(chunks[2].rows, [9, 10]);
//! # Ok::<(), reyin_batch::BatchError>(())
//! ```
#![forbid(unsafe_code)]

mod config;
mod error;
mod host;
#[cfg(feature = "core")]
mod host_core;
mod id;
mod issue;
pub mod limits;
pub mod pack;
#[cfg(feature = "core")]
pub mod pack_run;
mod plan;
mod planner;
mod policy;
#[cfg(feature = "core")]
pub mod queue;
mod reconcile;
mod retry;
mod row;
mod runner;
mod runner_host;
mod spec;
mod state;
#[cfg(feature = "core")]
mod store_core;
#[cfg(feature = "core")]
mod stored;
#[cfg(feature = "test-util")]
pub mod testing;
mod wipe;

pub use config::{
    BatchConfig, ControlCharPolicy, RetryOptions, RetryScope, StartMode, StartOptions,
};
pub use error::BatchError;
pub use host::{EditorTypedProof, LocalFileProof, OriginKind, PlanHost, PlanOrigin};
#[cfg(feature = "core")]
pub use host_core::{CorePlanHost, CoreRunnerHost, LocalUser};
pub use id::BatchId;
pub use issue::{BlockingIssue, InvalidRow, IssueKind, MAX_MESSAGE_BYTES, Notice, RowIssue};
pub use plan::{
    AppliedLimits, BatchPlan, CounterPreview, MAX_LISTED_INVALID, MAX_SAMPLE_CHARS,
    MAX_SAMPLE_ROWS, MAX_SAMPLE_TEXTS, Preview, SLUG_DRIVER_NOT_AUTOMATION_SAFE,
    SLUG_ESCAPE_ONLY_DRIVER, SLUG_LABEL_COUNT_UNPROVEN, SLUG_RAW_ELEMENT_IN_UNTRUSTED_BATCH,
    SamplePreview, SampleText, plan_batch,
};
pub use planner::{Chunk, PlannedRow, check_counts, plan_chunks, record_bytes, rows_per_chunk};
pub use reconcile::{CancelOrigin, JobSnapshot, reconcile_chunk, reconcile_chunk_rows};
pub use retry::{Doubt, ResumeFrom, RetryReport, RetryRow};
pub use row::{RowOp, RowState, RowStateKind, SkipReason};
pub use runner::{DriveOutcome, Lane, RecoveredBatch, RecoveredChunk, Runner, RunnerSetup};
pub use runner_host::{ChunkKey, ChunkSubmission, RowUpdate, RunnerHost, RunnerStore};
pub use spec::{BatchSpec, ReadyRow, RowQuantities, RowRange, Selection, TemplateRef};
pub use state::{BatchOp, BatchPauseReason, BatchState, BatchTransition, RowCounts};
#[cfg(feature = "core")]
pub use store_core::{CoreStore, DeferredBatch, FailedBatch, Recovery, Started, StoredBatch};
