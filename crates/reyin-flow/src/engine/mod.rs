//! The flow engine (spec sections 3.2, 6.1 to 6.4).
//!
//! # What the engine does
//!
//! * **Intake.** [`FlowEngine::submit`] matches an event to the enabled flows, derives the
//!   business key and version, and claims the event and creates the run in one store
//!   transaction. A replayed delivery, an event whose business key was already applied at
//!   the same or a newer version, and an echo of the flow's own write-back all create no
//!   run. A failed run keeps its claim: only a person re-runs it.
//! * **One retrier.** The engine alone retries (an executor makes one attempt). Defaults:
//!   an executor states its attempt count (5 for `http_request`, 3 for the print kinds
//!   and `notify`), a step may set its own, 5 at most; waits follow
//!   [`RetryPlan`]. A non-idempotent step whose outcome is unknown is never repeated: the
//!   run stops `Interrupted` with the audit event `needs_decision`. The one exception is a
//!   rate limit (`ActionErrorCode::RateLimited`): it is a definite "not done" answer, so a
//!   non-idempotent step is retried after it (with the backoff and `Retry-After` rules); every
//!   other retryable error, a timeout included, leaves a non-idempotent step's outcome unknown
//!   and stops the run.
//! * **Keys.** [`idem_key`] hashes ids only. The batch key is `flow:<run>:<step>`.
//! * **Safety at run time.** The engine makes no outbound call itself: every request and
//!   every notification goes through an executor the host registered (its guarded client),
//!   and a step's connection, printer and template must be declared by the flow. Print
//!   steps always carry `untrusted_values` and start their batch pending. Stored outputs
//!   and excerpts are scrubbed; excerpts hold shapes, never values.
//! * **Limits.** Queue length and queued payload bytes, runs in flight (global and per
//!   flow), the step and run timeouts, rows before mapping, and the per-run print cap.
//!
//! # Process death, and recovery
//!
//! Run progress lives in memory, so a process death loses the engine's copy; the store
//! keeps the claim, the run row, the write-ahead attempt rows and (stored before the run is
//! marked `Running`) the resume context. A redelivered event adopts a run that never
//! executed a step: `Queued`, or `Running` with no stored context. Everything else is left
//! to [`FlowEngine::recover`] (the module `recover.rs` has the full rules):
//!
//! * a run with **no stored context** is marked `Interrupted` (audit `needs_decision`,
//!   code `no_context`), never resumed with a null payload and never started over;
//! * a run with a readable, complete context resumes at its first unfinished step with the
//!   same keys when that step never started or is idempotent, otherwise it stays
//!   `Interrupted`; a stored output the scrubber changed is never reused;
//! * a run whose flow revision is gone ends `Failed` (`Internal`); a run that waited for a
//!   confirmation is `Interrupted` (the cap and the planned count lived in memory).
//!
//! [`FlowEngine::prune`] applies the retention of [`Retention`] and cancels a run nobody
//! confirmed for 24 hours; [`FlowEngine::history`] lists run records, which hold redacted
//! excerpts only ([`crate::history`]).
//!
//! # Store contract the engine relies on
//!
//! Two callers can read the same `Queued` run and both adopt it (the first may finish and
//! retire before the second enqueues). It cannot run twice because a conforming store
//! refuses `set_run_state` (and `save_context`) on a terminal run with
//! `StoreError::Conflict`, and the engine drops a run whose first write is refused. The
//! in-memory store's contract test (`terminal_run_refuses_state_and_context_writes`) and an
//! engine test with a stale store guard this.
//!
//! # Print guards
//!
//! Every live print step passes, in this order, before anything is submitted: the global
//! pause and the source's quarantine; the per-source token bucket (a label count that
//! finds it empty waits on the clock, and three empty finds within an hour quarantine the
//! connection); the per-event ceiling and the per-run cap (this run's labels so far); the
//! per-flow and global daily caps (a sliding 24 hours over the run store's ledger). The
//! labels counted are the physical labels the driver reports for the encoded job
//! (`PrintPlan::physical_labels`); an unknown count fails the step closed. A breach writes
//! `cap_hit` and `run_awaiting_confirmation`, quarantines the source connection, and parks
//! the run: nothing is submitted, nothing is retried. Only
//! [`FlowEngine::confirm_run`] (a local actor) moves it, and only after the connection the
//! hit quarantined was released. A confirmation covers the one step that hit the cap and
//! the label count it planned; every later step is checked in full, and the pause, the
//! quarantine and the global daily cap are never skipped. A confirmed step is still counted
//! in the ledger and its batch is created pending. Labels of a step that failed but may
//! have printed count against the run's cap and the event ceiling. The check and the ledger add of a reservation are one critical section; the
//! reservation is reconciled to the labels the executor reports, given back only when no
//! label can exist (a definite refusal), and kept when the outcome is unknown.
//!
//! The host config owns every number ([`EngineConfig`]); a flow file may only lower the
//! per-run and per-day caps. Caps bind auto-start flows exactly like the others: a batch
//! starts only when the flow is in `auto_start_flows` and every cap passed; otherwise it
//! is created pending.
//!
//! An event whose source bucket needs longer to refill than its run has left goes back to
//! `Queued` and is not taken before the refill; it is neither timed out nor lost, and its
//! empty find counts once toward quarantine. Every safety audit row is written with
//! retries; a row that cannot be written is an error to the caller or stops the run for a
//! retry. The daily window never forgets rows because the wall clock stepped back.
//!
//! The pause, the quarantines and the buckets are held in memory: a restart refills the
//! buckets, and releasing a quarantine refills its bucket. A host that must keep the pause
//! and the quarantines across a restart records them itself and passes them back through
//! `EngineConfig::start_paused` and `EngineConfig::quarantined_connections`.
//!
//! At run time the engine asks the host again (`EngineDeps::with_host`) whether each
//! payload or response field the flow's requests are traced to is still exportable and whether a print
//! template holds a raw printer-command element; without a host a step that sends any
//! non-literal value is refused.
//!
//! # Not built
//!
//! The `RunEvent` stream. [`FlowEngine::drain`] is built and returns a [`DrainReport`]. The decision step for an `Interrupted`
//! run is [`FlowEngine::resolve_run`] (retry or skip; abandoning is the host's own
//! `finish_run` on the run store, as before). The pause,
//! the quarantines and the token buckets are not restored by `recover`: the host passes them
//! back through [`EngineConfig`].

mod backoff;
mod builtin;
mod caps;
mod drain;
mod intake;
mod keys;
mod race;
mod recover;
mod runner;
mod scrub;
mod state;

pub use backoff::{MAX_RETRY_AFTER, RetryPlan};
pub use builtin::{
    PrintLabelAction, RAW_ELEMENT_MESSAGE, RunBatchAction, SetVariableAction, UNSAFE_DRIVER_MESSAGE,
};
pub use drain::{CANCEL_GRACE, DRAIN_MAX_EXTRA, DrainReport};
pub use intake::{AwaitHold, AwaitingInfo, FlowEngine, RunHandle};
pub use keys::idem_key;
pub use recover::{Decision, PruneOutcome, RecoveryReport};
pub use state::{ActionRegistry, EngineConfig, EngineDeps, QuarantineHook, Retention};
