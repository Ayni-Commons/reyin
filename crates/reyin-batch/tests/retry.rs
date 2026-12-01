//! Tests of retry and of resolving doubtful rows, on the in-memory doubles: no printer and
//! no core. A crash is simulated at every call of a round (before and after the call's
//! effect), the runner is rebuilt from the journal, and the label log must show no label
//! printed twice (except the one a person chose to resend).
#![allow(clippy::unwrap_used, missing_docs)]

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use reyin_batch::testing::{Failpoints, MemStore, SimCore};
use reyin_batch::{
    BatchError, BatchId, BatchPauseReason, BatchState, Chunk, ChunkKey, PlannedRow, RecoveredBatch,
    RecoveredChunk, ResumeFrom, RetryOptions, RetryReport, RetryScope, RowState, Runner,
    RunnerSetup, plan_chunks,
};
use reyin_model::ErrorCode;
use reyin_model::event::{JobState, PauseReason};
use time::macros::datetime;

type R = Runner<MemStore, SimCore>;

const START: i64 = 1000;
const REFUSED: ErrorCode = ErrorCode::EInvalidDocument;

fn block_on<F: Future>(f: F) -> F::Output {
    let mut f = pin!(f);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

struct H {
    fp: Failpoints,
    core: SimCore,
    store: MemStore,
    chunks: Vec<Chunk>,
    id: BatchId,
    max_attempts: u8,
}

fn harness(rows: u32, copies: u32, chunk_size: u32) -> H {
    let planned: Vec<PlannedRow> = (1..=rows).map(|n| PlannedRow::new(n, 10)).collect();
    let chunks = plan_chunks(&planned, copies, chunk_size).unwrap();
    let fp = Failpoints::new();
    H {
        core: SimCore::new(fp.clone(), START),
        store: MemStore::new(fp.clone(), BatchState::Running, &chunks),
        fp,
        chunks,
        id: BatchId::new(),
        max_attempts: 5,
    }
}

fn setup(h: &H, window: u8) -> RunnerSetup {
    let mut s = RunnerSetup::new(h.id.clone(), datetime!(2024-06-01 12:00 UTC), true, false);
    s.window = window;
    s.max_attempts = h.max_attempts;
    s
}

fn runner(h: &H, window: u8, state: BatchState) -> R {
    Runner::new(
        h.store.clone(),
        h.core.clone(),
        setup(h, window),
        h.chunks.clone(),
        state,
    )
    .unwrap()
}

fn recover(h: &H, window: u8) -> Result<R, BatchError> {
    block_on(Runner::recover(
        h.store.clone(),
        h.core.clone(),
        setup(h, window),
        h.store.recovered(&h.chunks),
    ))
}

/// Drive and print until the batch is finished or paused.
fn run(r: &mut R, core: &SimCore, labels_per_round: u32) -> Result<BatchState, BatchError> {
    for _ in 0..100_000 {
        block_on(r.drive())?;
        if r.state().is_finished() || r.state() == BatchState::Paused {
            return Ok(r.state());
        }
        core.advance(labels_per_round);
    }
    panic!("did not finish");
}

fn count(r: &R, f: impl Fn(RowState) -> bool) -> usize {
    r.rows().filter(|(_, s)| f(*s)).count()
}

fn is_failed(s: RowState) -> bool {
    matches!(s, RowState::Failed(_))
}

/// Six rows, two copies, chunks of two rows, chunk 2 refused: rows 3 and 4 fail and the batch
/// finishes `CompletedWithFailures`. The refusal is lifted.
fn partly_failed() -> (H, R) {
    let h = harness(6, 2, 2);
    h.core.reject_chunk(2, REFUSED);
    let mut r = runner(&h, 1, BatchState::Running);
    assert_eq!(
        run(&mut r, &h.core, 2).unwrap(),
        BatchState::CompletedWithFailures
    );
    assert_eq!(h.store.row(3), Some(RowState::Failed(REFUSED)));
    assert_eq!(h.store.row(4), Some(RowState::Failed(REFUSED)));
    h.core.accept_all_chunks();
    (h, r)
}

/// No label twice, none missing, and every counter unique.
fn assert_each_label_once(core: &SimCore, rows: u32, copies: u32, ctx: &str) {
    let printed = core.printed();
    let mut seen = BTreeMap::new();
    for l in &printed {
        assert!(
            seen.insert((l.row_no, l.copy), l.counter).is_none(),
            "{ctx}: printed twice {l:?}"
        );
    }
    assert_eq!(printed.len() as u32, rows * copies, "{ctx}");
    let mut counters: Vec<i64> = printed.iter().map(|l| l.counter).collect();
    counters.sort_unstable();
    counters.dedup();
    assert_eq!(counters.len(), printed.len(), "{ctx}: counters are unique");
}

// ---- retry after a partial failure ---------------------------------------------------------

#[test]
fn retry_after_a_partial_failure_prints_only_the_failed_rows_once() {
    let (h, mut r) = partly_failed();
    let before = h.core.printed();
    assert_eq!(before.len(), 8, "rows 1, 2, 5 and 6 printed twice each");
    assert!(before.iter().all(|l| ![3, 4].contains(&l.row_no)));

    let report = block_on(r.retry_failed(RetryOptions::default())).unwrap();
    assert_eq!(
        (report.retried, report.exhausted, report.new_chunks),
        (2, 0, 1)
    );
    assert_eq!(r.state(), BatchState::Running);
    assert_eq!(h.store.state(), BatchState::Running);
    // New chunk number above every number ever issued, so a new key.
    assert_eq!(h.store.last_chunk(), 4);
    assert_ne!(ChunkKey::new(&h.id, 4), ChunkKey::new(&h.id, 2));
    // A row is counted once: its old slot is superseded.
    assert_eq!(r.counts().failed, 0);
    assert_eq!(r.counts().queued, 2);
    assert_eq!(r.counts().printed, 4);
    assert_eq!(r.rows().count(), 6);
    assert_eq!(r.attempts(3), Some(1));
    assert_eq!(r.attempts(1), Some(0));
    assert_eq!(h.store.attempts(3), 1);
    assert_eq!(h.store.attempts(5), 0);

    assert_eq!(run(&mut r, &h.core, 2).unwrap(), BatchState::Completed);
    assert_each_label_once(&h.core, 6, 2, "retry");
    // The retried labels went out in the new job, with counters after everything allocated.
    let retried: Vec<_> = h
        .core
        .printed()
        .into_iter()
        .filter(|l| l.chunk_no == 4)
        .collect();
    assert_eq!(retried.len(), 4);
    assert!(retried.iter().all(|l| [3, 4].contains(&l.row_no)));
    assert!(retried.iter().all(|l| l.counter >= START + 8));
    assert_eq!(h.core.submit_calls(1), 1);
    assert_eq!(h.core.submit_calls(3), 1);
    assert_eq!(h.core.submit_calls(4), 1);
    assert!(h.store.rows().values().all(|s| *s == RowState::Printed));
    assert_eq!(r.counts().printed, 6);
}

#[test]
fn a_retried_row_that_fails_again_is_retried_in_a_later_chunk_with_a_new_number() {
    let (h, mut r) = partly_failed();
    h.core.reject_chunk(4, REFUSED);
    block_on(r.retry_failed(RetryOptions::default())).unwrap();
    assert_eq!(
        run(&mut r, &h.core, 2).unwrap(),
        BatchState::CompletedWithFailures
    );
    assert_eq!(r.attempts(3), Some(1));
    h.core.accept_all_chunks();
    let rep = block_on(r.retry_failed(RetryOptions::default())).unwrap();
    assert_eq!((rep.retried, rep.new_chunks), (2, 1));
    assert_eq!(h.store.last_chunk(), 5, "4 is never reused");
    assert_eq!(r.attempts(3), Some(2));
    assert_eq!(run(&mut r, &h.core, 2).unwrap(), BatchState::Completed);
    assert_each_label_once(&h.core, 6, 2, "second round");
    assert_eq!(
        h.core.submit_calls(4),
        1,
        "the refused chunk is not sent again"
    );
    assert_eq!(h.core.submit_calls(5), 1);
}

#[test]
fn a_restart_between_rounds_keeps_the_chunks_attempts_and_numbers() {
    let (h, mut r) = partly_failed();
    h.core.reject_chunk(4, REFUSED);
    block_on(r.retry_failed(RetryOptions::default())).unwrap();
    run(&mut r, &h.core, 2).unwrap();
    drop(r);
    let mut r = recover(&h, 1).unwrap();
    assert_eq!(r.state(), BatchState::CompletedWithFailures);
    assert_eq!(r.attempts(3), Some(1));
    assert_eq!(r.rows().count(), 6);
    assert_eq!(r.counts().failed, 2);
    h.core.accept_all_chunks();
    block_on(r.retry_failed(RetryOptions::default())).unwrap();
    assert_eq!(h.store.last_chunk(), 5);
    assert_eq!(run(&mut r, &h.core, 2).unwrap(), BatchState::Completed);
    assert_each_label_once(&h.core, 6, 2, "restart between rounds");
}

#[test]
fn a_number_the_journal_issued_is_never_reused_even_when_no_chunk_holds_rows() {
    let (h, r) = partly_failed();
    drop(r);
    // The journal remembers a higher number than any chunk it can rebuild.
    let rec = h.store.recovered(&h.chunks).with_last_chunk(3);
    let mut r = block_on(Runner::recover(
        h.store.clone(),
        h.core.clone(),
        setup(&h, 1),
        rec,
    ))
    .unwrap();
    block_on(r.retry_failed(RetryOptions::default())).unwrap();
    assert_eq!(h.store.last_chunk(), 4);
    // A recovered batch whose last number is higher still: the retry goes above it.
    let (h2, r2) = partly_failed();
    drop(r2);
    let rec = h2.store.recovered(&h2.chunks).with_last_chunk(10);
    let mut r2 = block_on(Runner::recover(
        h2.store.clone(),
        h2.core.clone(),
        setup(&h2, 1),
        rec,
    ))
    .unwrap();
    block_on(r2.retry_failed(RetryOptions::default())).unwrap();
    assert_eq!(h2.store.last_chunk(), 11);
}

// ---- scope ---------------------------------------------------------------------------------

/// Four rows in two chunks. Chunk 1's job is lost (its rows are doubtful) and chunk 2's job
/// fails before printing: row 3 is doubtful, row 4 failed.
fn doubtful_and_failed() -> (H, R) {
    let h = harness(4, 1, 2);
    let mut r = runner(&h, 2, BatchState::Running);
    block_on(r.drive()).unwrap();
    h.core.lose_job(1);
    h.core.fail_job(2, ErrorCode::EPrinterOffline);
    assert_eq!(
        run(&mut r, &h.core, 2).unwrap(),
        BatchState::CompletedWithFailures
    );
    let rows: Vec<RowState> = r.rows().map(|(_, s)| s).collect();
    assert_eq!(
        rows,
        [
            RowState::Interrupted,
            RowState::Interrupted,
            RowState::Interrupted,
            RowState::Failed(ErrorCode::EPrinterOffline)
        ]
    );
    (h, r)
}

#[test]
fn the_default_scope_never_resends_a_doubtful_row() {
    let (h, mut r) = doubtful_and_failed();
    let rep = block_on(r.retry_failed(RetryOptions::default())).unwrap();
    assert_eq!((rep.retried, rep.exhausted, rep.new_chunks), (1, 0, 1));
    assert_eq!(
        run(&mut r, &h.core, 2).unwrap(),
        BatchState::CompletedWithFailures
    );
    let printed = h.core.printed();
    assert_eq!(printed.len(), 1);
    assert_eq!(printed[0].row_no, 4);
    assert_eq!(count(&r, |s| s == RowState::Interrupted), 3);
    assert_eq!(r.attempts(1), Some(0));
    // Nothing left that the default scope takes: a repeat changes nothing.
    let writes = h.store.writes();
    let rep = block_on(r.retry_failed(RetryOptions::default())).unwrap();
    assert_eq!(rep, RetryReport::default());
    assert_eq!(h.store.writes(), writes);
    assert_eq!(r.state(), BatchState::CompletedWithFailures);
}

#[test]
fn the_wide_scope_resends_doubtful_rows_by_explicit_choice_only() {
    let (h, mut r) = doubtful_and_failed();
    let opts = RetryOptions::with_scope(RetryScope::FailedAndInterrupted);
    let rep = block_on(r.retry_failed(opts)).unwrap();
    assert_eq!((rep.retried, rep.new_chunks), (4, 1));
    assert_eq!(run(&mut r, &h.core, 2).unwrap(), BatchState::Completed);
    assert_each_label_once(&h.core, 4, 1, "wide scope");
    for n in 1..=4 {
        assert_eq!(r.attempts(n), Some(1));
    }
}

// ---- attempts cap --------------------------------------------------------------------------

#[test]
fn the_attempts_cap_stops_retries_and_reports_the_rows() {
    let mut h = harness(2, 1, 2);
    h.max_attempts = 2;
    h.core.reject_next_submits(50, REFUSED);
    let mut r = runner(&h, 1, BatchState::Running);
    assert_eq!(
        run(&mut r, &h.core, 2).unwrap(),
        BatchState::CompletedWithFailures
    );
    for round in 1..=2u32 {
        let rep = block_on(r.retry_failed(RetryOptions::default())).unwrap();
        assert_eq!(
            (rep.retried, rep.exhausted, rep.new_chunks),
            (2, 0, 1),
            "round {round}"
        );
        assert_eq!(
            run(&mut r, &h.core, 2).unwrap(),
            BatchState::CompletedWithFailures
        );
        assert_eq!(r.attempts(1), Some(round));
    }
    let last = h.store.last_chunk();
    let calls = h.core.submit_calls(last + 1);
    let writes = h.store.writes();
    let rep = block_on(r.retry_failed(RetryOptions::default())).unwrap();
    assert_eq!((rep.retried, rep.exhausted, rep.new_chunks), (0, 2, 0));
    assert_eq!(r.state(), BatchState::CompletedWithFailures);
    assert_eq!(h.store.writes(), writes, "nothing was written");
    assert_eq!(h.store.last_chunk(), last);
    assert_eq!(h.core.submit_calls(last + 1), calls);
    // A restart keeps the count: the cap cannot be reset by recovering.
    drop(r);
    let mut r = recover(&h, 1).unwrap();
    let rep = block_on(r.retry_failed(RetryOptions::default())).unwrap();
    assert_eq!((rep.retried, rep.exhausted), (0, 2));
    // A cap of one lets only the rows with fewer retries through.
    assert_eq!(h.store.attempts(1), 2);
}

#[test]
fn the_cap_is_per_row_and_the_rest_of_the_batch_is_retried() {
    let mut h = harness(4, 1, 2);
    h.max_attempts = 1;
    h.core.reject_chunk(1, REFUSED);
    let mut r = runner(&h, 1, BatchState::Running);
    run(&mut r, &h.core, 2).unwrap();
    // Round 1: rows 1 and 2 retried (and refused again, chunk 3).
    h.core.reject_chunk(3, REFUSED);
    block_on(r.retry_failed(RetryOptions::default())).unwrap();
    run(&mut r, &h.core, 2).unwrap();
    assert_eq!(r.attempts(1), Some(1));
    assert_eq!(r.counts().failed, 2);
    // Rows 1 and 2 are at the cap; nothing else failed.
    let rep = block_on(r.retry_failed(RetryOptions::default())).unwrap();
    assert_eq!((rep.retried, rep.exhausted), (0, 2));
}

// ---- state and options ---------------------------------------------------------------------

#[test]
fn retry_is_refused_outside_completed_with_failures_and_writes_nothing() {
    let h = harness(4, 1, 2);
    let mut pending = runner(&h, 1, BatchState::Pending);
    let writes = h.store.writes();
    let e = block_on(pending.retry_failed(RetryOptions::default())).unwrap_err();
    assert_eq!(e.code(), ErrorCode::EBatchState);
    assert!(matches!(
        e,
        BatchError::InvalidState {
            op: "retry_failed",
            ..
        }
    ));
    drop(pending);

    let mut running = runner(&h, 1, BatchState::Running);
    block_on(running.drive()).unwrap();
    assert!(block_on(running.retry_failed(RetryOptions::default())).is_err());
    block_on(running.pause()).unwrap();
    assert!(block_on(running.retry_failed(RetryOptions::default())).is_err());
    block_on(running.cancel()).unwrap();
    for _ in 0..10 {
        block_on(running.drive()).unwrap();
        h.core.advance(1);
    }
    assert!(block_on(running.retry_failed(RetryOptions::default())).is_err());
    assert!(h.store.writes() > writes);

    let h = harness(2, 1, 2);
    let mut done = runner(&h, 1, BatchState::Running);
    assert_eq!(run(&mut done, &h.core, 2).unwrap(), BatchState::Completed);
    let writes = h.store.writes();
    assert!(block_on(done.retry_failed(RetryOptions::default())).is_err());
    assert_eq!(h.store.writes(), writes);
    assert_eq!(h.store.last_chunk(), 1);
}

#[test]
fn a_retry_with_a_new_render_time_is_refused() {
    let (h, mut r) = partly_failed();
    let writes = h.store.writes();
    let mut opts = RetryOptions::default();
    opts.repin_now = true;
    let e = block_on(r.retry_failed(opts)).unwrap_err();
    assert!(matches!(e, BatchError::InvalidSpec { field: "repin_now" }));
    assert_eq!(h.store.writes(), writes);
    assert_eq!(r.state(), BatchState::CompletedWithFailures);
}

// ---- secrets ------------------------------------------------------------------------------

#[test]
fn a_retry_without_the_stored_values_is_not_resumable_and_writes_nothing() {
    let (h, mut r) = partly_failed();
    h.core.set_records_available(false);
    let writes = h.store.writes();
    let e = block_on(r.retry_failed(RetryOptions::default())).unwrap_err();
    assert!(matches!(e, BatchError::NotResumable));
    assert_eq!(e.code(), ErrorCode::EUnsupportedOption);
    assert_eq!(h.store.writes(), writes);
    assert_eq!(r.state(), BatchState::CompletedWithFailures);
    assert_eq!(h.store.last_chunk(), 3);
    // The values are supplied again: the same call works.
    h.core.set_records_available(true);
    block_on(r.retry_failed(RetryOptions::default())).unwrap();
    assert_eq!(run(&mut r, &h.core, 2).unwrap(), BatchState::Completed);
}

#[test]
fn a_secret_batch_after_a_restart_needs_its_values_before_a_retry() {
    let h = harness(6, 1, 2);
    let mut s = setup(&h, 2);
    s.contains_secrets = true;
    let mut r = Runner::new(
        h.store.clone(),
        h.core.clone(),
        s.clone(),
        h.chunks.clone(),
        BatchState::Running,
    )
    .unwrap();
    block_on(r.drive()).unwrap();
    h.core.advance(1);
    h.core.pause_job(1, PauseReason::SecretsNotRetained);
    drop(r);
    // The process restarted: the values are gone.
    h.core.set_records_available(false);
    let mut r = block_on(Runner::recover(
        h.store.clone(),
        h.core.clone(),
        s,
        h.store.recovered(&h.chunks),
    ))
    .unwrap();
    assert_eq!(r.state(), BatchState::CompletedWithFailures);
    let wide = RetryOptions::with_scope(RetryScope::FailedAndInterrupted);
    let writes = h.store.writes();
    assert!(matches!(
        block_on(r.retry_failed(wide)).unwrap_err(),
        BatchError::NotResumable
    ));
    assert_eq!(h.store.writes(), writes);
    // The default scope has nothing to retry and says so without asking for values.
    let none = block_on(r.retry_failed(RetryOptions::default())).unwrap();
    assert_eq!((none.retried, none.new_chunks), (0, 0));
    // The values are supplied again: the doubtful rows go out again, on purpose, and the old
    // job that can never print is canceled first.
    h.core.set_records_available(true);
    let rep = block_on(r.retry_failed(wide)).unwrap();
    assert_eq!(rep.retried, 5);
    assert_eq!(h.core.job_state(1), Some(JobState::Canceled));
    assert_eq!(run(&mut r, &h.core, 3).unwrap(), BatchState::Completed);
    let printed = h.core.printed();
    for n in 2..=6 {
        assert_eq!(
            printed.iter().filter(|l| l.row_no == n).count(),
            1,
            "row {n}"
        );
    }
    assert_eq!(printed.iter().filter(|l| l.row_no == 1).count(), 1);
}

// ---- crash at every call of a retry round --------------------------------------------------

/// One action of a person or of the service, until the batch is done.
fn act(r: &mut R, core: &SimCore) -> Result<bool, BatchError> {
    match r.state() {
        BatchState::Completed => return Ok(true),
        BatchState::CompletedWithFailures => {
            if r.rows().any(|(_, s)| is_failed(s)) {
                block_on(r.retry_failed(RetryOptions::default()))?;
            } else {
                return Ok(true);
            }
        }
        BatchState::Paused => block_on(r.resume())?,
        BatchState::Running => {
            block_on(r.drive())?;
            core.advance(2);
        }
        _ => return Ok(true),
    }
    Ok(false)
}

/// A retry round with an optional crash at call `crash` (numbered from the start of the
/// round), then restart, resume and retry again as often as it takes. Returns the number of
/// calls a clean round makes.
fn retry_round(crash: Option<(usize, bool)>) -> usize {
    let (h, mut r) = partly_failed();
    h.fp.revive();
    if let Some((step, after)) = crash {
        h.fp.crash_at(step, after);
    }
    let mut clean_calls = None;
    let mut restarts = 0;
    for _ in 0..200 {
        match act(&mut r, &h.core) {
            Ok(true) => break,
            Ok(false) => {
                if crash.is_none() && r.state() == BatchState::Running && clean_calls.is_none() {
                    // Calls made by retry_failed itself, the first action of the round.
                    clean_calls = Some(h.fp.steps());
                }
            }
            Err(_) => {
                assert!(h.fp.crashed(), "{crash:?}: only the crash may fail");
                drop(r);
                h.fp.revive();
                restarts += 1;
                r = recover(&h, 1).unwrap();
                // A restart never prints by itself.
                if r.state() == BatchState::Running {
                    unreachable!("a restart pauses a running batch");
                }
            }
        }
    }
    assert_eq!(r.state(), BatchState::Completed, "{crash:?}");
    assert!(restarts <= 1, "{crash:?}");
    assert_each_label_once(&h.core, 6, 2, &format!("{crash:?}"));
    assert!(
        h.store.rows().values().all(|s| *s == RowState::Printed),
        "{crash:?}"
    );
    // Each chunk number reached core at most once, and a job exists for each that did.
    for n in 1..=h.store.last_chunk() {
        assert!(h.core.submit_calls(n) <= 1, "{crash:?} chunk {n}");
    }
    assert_eq!(
        h.core.jobs(),
        3,
        "{crash:?}: chunks 1, 3 and one retry chunk"
    );
    assert!(
        h.store.attempts(3) <= 2 && h.store.attempts(3) >= 1,
        "{crash:?}"
    );
    assert_eq!(h.store.attempts(1), 0);
    // Counters of the retried labels come after the rest, never reused.
    let counters: Vec<i64> = h.core.printed().iter().map(|l| l.counter).collect();
    let mut sorted = counters.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), counters.len());
    clean_calls.unwrap_or(0)
}

#[test]
fn a_retry_round_survives_a_crash_at_every_call() {
    let clean = retry_round(None);
    assert!(clean >= 4, "a round makes several calls, got {clean}");
    for step in 1..=clean + 6 {
        for after in [false, true] {
            retry_round(Some((step, after)));
        }
    }
}

#[test]
fn a_crash_after_the_attempt_is_counted_never_lets_a_row_pass_the_cap() {
    let mut worst = 0;
    for step in 1..=14 {
        for after in [false, true] {
            let mut h = harness(2, 1, 2);
            h.max_attempts = 3;
            h.core.reject_next_submits(1, REFUSED);
            let mut r = runner(&h, 1, BatchState::Running);
            run(&mut r, &h.core, 2).unwrap();
            h.fp.revive();
            h.fp.crash_at(step, after);
            let crashed = block_on(r.retry_failed(RetryOptions::default())).is_err();
            drop(r);
            h.fp.revive();
            let mut r = recover(&h, 1).unwrap();
            for _ in 0..3 {
                if r.state() == BatchState::Paused {
                    block_on(r.resume()).unwrap();
                }
                run(&mut r, &h.core, 2).unwrap();
                if r.state() == BatchState::CompletedWithFailures && r.counts().failed > 0 {
                    block_on(r.retry_failed(RetryOptions::default())).unwrap();
                }
            }
            run(&mut r, &h.core, 2).unwrap();
            worst = worst.max(h.store.attempts(1));
            // Two calls at most were needed; the cap is three.
            assert!(
                h.store.attempts(1) <= 2,
                "step {step} after {after} crashed {crashed}"
            );
        }
    }
    assert!(worst >= 1);
}

// ---- resolve_interrupted -------------------------------------------------------------------

/// Four rows in one chunk; labels 1 to 3 printed; label 3 printed but lost its acknowledgement:
/// the job waits for a person and row 3 is doubtful.
fn doubtful_label() -> (H, R) {
    let h = harness(4, 1, 4);
    let mut r = runner(&h, 1, BatchState::Running);
    block_on(r.drive()).unwrap();
    h.core.advance(3);
    h.core.doubt_last_label(1);
    block_on(r.drive()).unwrap();
    assert_eq!(h.core.printed().len(), 3);
    assert_eq!(r.rows().nth(2), Some((3, RowState::Interrupted)));
    assert_eq!(r.state(), BatchState::Paused);
    assert_eq!(
        r.pause_reason(),
        Some(&BatchPauseReason::Printer {
            reason: PauseReason::NeedsUser {
                doubtful_from: 3,
                doubtful_to: 3
            }
        })
    );
    (h, r)
}

fn count_of(core: &SimCore, row: u32) -> usize {
    core.printed().iter().filter(|l| l.row_no == row).count()
}

#[test]
fn nothing_resolves_a_doubtful_row_by_itself() {
    let (h, mut r) = doubtful_label();
    // Neither a resume of the batch, nor more rounds, nor the printer's time.
    block_on(r.resume()).unwrap();
    for _ in 0..20 {
        block_on(r.drive()).unwrap();
        h.core.advance(5);
    }
    assert_eq!(h.core.printed().len(), 3, "nothing was resent");
    assert_eq!(r.rows().nth(2), Some((3, RowState::Interrupted)));
    assert_eq!(h.core.job_state(1), Some(JobState::Paused));
    assert!(h.core.resumes().is_empty());
    // A restart does not resolve it either.
    drop(r);
    let mut r = recover(&h, 1).unwrap();
    block_on(r.resume()).unwrap();
    for _ in 0..20 {
        block_on(r.drive()).unwrap();
        h.core.advance(5);
    }
    assert_eq!(h.core.printed().len(), 3);
    assert!(h.core.resumes().is_empty());
}

#[test]
fn first_unconfirmed_resends_the_doubtful_label_and_may_duplicate_it() {
    let (h, mut r) = doubtful_label();
    block_on(r.resolve_interrupted(ResumeFrom::FirstUnconfirmed)).unwrap();
    assert_eq!(h.core.resumes(), [(1, ResumeFrom::FirstUnconfirmed)]);
    assert!(matches!(
        r.rows().nth(2).unwrap().1,
        RowState::Queued | RowState::Printing
    ));
    assert_eq!(
        r.state(),
        BatchState::Running,
        "the printer problem is over"
    );
    assert_eq!(run(&mut r, &h.core, 2).unwrap(), BatchState::Completed);
    // The doubtful label had printed: now twice. Every other label once.
    assert_eq!(count_of(&h.core, 3), 2);
    for n in [1, 2, 4] {
        assert_eq!(count_of(&h.core, n), 1, "row {n}");
    }
    assert!(h.store.rows().values().all(|s| *s == RowState::Printed));
}

#[test]
fn skip_never_resends_and_leaves_the_row_for_a_person() {
    let (h, mut r) = doubtful_label();
    block_on(r.resolve_interrupted(ResumeFrom::Skip)).unwrap();
    assert_eq!(h.core.resumes(), [(1, ResumeFrom::Skip)]);
    assert_eq!(r.rows().nth(2).unwrap().1, RowState::Interrupted);
    assert_eq!(
        run(&mut r, &h.core, 2).unwrap(),
        BatchState::CompletedWithFailures
    );
    for n in [1, 2, 3, 4] {
        assert_eq!(count_of(&h.core, n), 1, "row {n}");
    }
    assert_eq!(h.store.row(3), Some(RowState::Interrupted));
    assert_eq!(h.store.row(4), Some(RowState::Printed));
    // The door stays open for a person: the wide retry resends it, once, on purpose.
    let wide = RetryOptions::with_scope(RetryScope::FailedAndInterrupted);
    assert_eq!(block_on(r.retry_failed(wide)).unwrap().retried, 1);
    assert_eq!(run(&mut r, &h.core, 2).unwrap(), BatchState::Completed);
    assert_eq!(count_of(&h.core, 3), 2);
}

#[test]
fn a_label_choice_resends_from_that_label_on() {
    // Label 3 is the doubtful one: starting at 3 resends it.
    let (h, mut r) = doubtful_label();
    block_on(r.resolve_interrupted(ResumeFrom::Label(3))).unwrap();
    assert_eq!(run(&mut r, &h.core, 2).unwrap(), BatchState::Completed);
    assert_eq!(count_of(&h.core, 3), 2);
    // Starting after it (label 4) resends nothing and leaves the row doubtful, like Skip.
    let (h, mut r) = doubtful_label();
    block_on(r.resolve_interrupted(ResumeFrom::Label(4))).unwrap();
    assert_eq!(
        run(&mut r, &h.core, 2).unwrap(),
        BatchState::CompletedWithFailures
    );
    assert_eq!(count_of(&h.core, 3), 1);
    assert_eq!(h.store.row(3), Some(RowState::Interrupted));
    // A label below the first unconfirmed one starts at that one.
    let (h, mut r) = doubtful_label();
    block_on(r.resolve_interrupted(ResumeFrom::Label(1))).unwrap();
    assert_eq!(run(&mut r, &h.core, 2).unwrap(), BatchState::Completed);
    assert_eq!(count_of(&h.core, 1), 1);
    assert_eq!(count_of(&h.core, 3), 2);
}

#[test]
fn there_must_be_a_job_waiting_for_a_person() {
    // Nothing doubtful.
    let h = harness(2, 1, 2);
    let mut r = runner(&h, 1, BatchState::Running);
    block_on(r.drive()).unwrap();
    let e = block_on(r.resolve_interrupted(ResumeFrom::Skip)).unwrap_err();
    assert!(matches!(
        e,
        BatchError::InvalidState {
            op: "resolve_interrupted",
            ..
        }
    ));
    assert!(h.core.resumes().is_empty());
    // A finished batch (its doubtful rows are for retry, not resolve).
    let (h, mut r) = doubtful_and_failed();
    assert!(block_on(r.resolve_interrupted(ResumeFrom::FirstUnconfirmed)).is_err());
    assert!(h.core.resumes().is_empty());
    // A second choice finds nothing waiting: it is refused, not silently ignored.
    let (h, mut r) = doubtful_label();
    block_on(r.resolve_interrupted(ResumeFrom::FirstUnconfirmed)).unwrap();
    assert!(block_on(r.resolve_interrupted(ResumeFrom::Skip)).is_err());
    assert_eq!(h.core.resumes().len(), 1);
}

/// Every call of the resolve, crashed before and after its effect: the label is never
/// resent without the choice, and once chosen it is resent at most once.
fn resolve_round(crash: Option<(usize, bool)>) -> usize {
    let (h, mut r) = doubtful_label();
    h.fp.revive();
    if let Some((step, after)) = crash {
        h.fp.crash_at(step, after);
    }
    let result = block_on(r.resolve_interrupted(ResumeFrom::FirstUnconfirmed));
    let steps = h.fp.steps();
    if result.is_ok() {
        // The planned crash lies beyond this call: disarm it.
        h.fp.revive();
    }
    if result.is_err() {
        assert!(h.fp.crashed(), "{crash:?}");
        drop(r);
        h.fp.revive();
        r = recover(&h, 1).unwrap();
        if h.core.job_state(1) == Some(JobState::Paused) {
            // Core was never told: nothing was resent, the row is doubtful again.
            assert_eq!(h.core.printed().len(), 3, "{crash:?}");
            assert_eq!(
                r.rows().nth(2).unwrap().1,
                RowState::Interrupted,
                "{crash:?}"
            );
            if r.state() == BatchState::Paused {
                block_on(r.resume()).unwrap();
            }
            block_on(r.drive()).unwrap();
            h.core.advance(5);
            assert_eq!(
                h.core.printed().len(),
                3,
                "{crash:?}: still waiting for the choice"
            );
            block_on(r.resolve_interrupted(ResumeFrom::FirstUnconfirmed)).unwrap();
        } else if r.state() == BatchState::Paused {
            block_on(r.resume()).unwrap();
        }
    }
    assert_eq!(
        run(&mut r, &h.core, 2).unwrap(),
        BatchState::Completed,
        "{crash:?}"
    );
    assert_eq!(count_of(&h.core, 3), 2, "{crash:?}: resent once, as chosen");
    for n in [1, 2, 4] {
        assert_eq!(count_of(&h.core, n), 1, "{crash:?} row {n}");
    }
    assert_eq!(h.core.resumes().len(), 1, "{crash:?}");
    assert!(
        h.store.rows().values().all(|s| *s == RowState::Printed),
        "{crash:?}"
    );
    steps
}

#[test]
fn resolving_survives_a_crash_at_every_call() {
    let clean = resolve_round(None);
    assert!(clean >= 3, "got {clean}");
    for step in 1..=clean + 3 {
        for after in [false, true] {
            resolve_round(Some((step, after)));
        }
    }
}

#[test]
fn a_refusal_by_core_leaves_the_rows_doubtful_and_sends_nothing() {
    let (h, mut r) = doubtful_label();
    // Core is no longer able to resume the job (it ended in the meantime).
    h.core.fail_job(1, ErrorCode::EPrinterOffline);
    let e = block_on(r.resolve_interrupted(ResumeFrom::FirstUnconfirmed));
    assert!(e.is_err(), "no job is waiting any more");
    assert_eq!(h.core.printed().len(), 3);
    assert_ne!(r.rows().nth(2).unwrap().1, RowState::Printed);
}

// ---- shapes and values ---------------------------------------------------------------------

#[test]
fn recovered_retry_chunks_are_checked_before_anything_is_built() {
    let (h, r) = partly_failed();
    drop(r);
    h.core.reject_chunk(4, REFUSED);
    let mut r = recover(&h, 1).unwrap();
    block_on(r.retry_failed(RetryOptions::default())).unwrap();
    run(&mut r, &h.core, 2).unwrap();
    drop(r);
    let good = h.store.recovered(&h.chunks);
    assert!(good.chunks.iter().any(|c| c.retry));
    let build = |edit: &dyn Fn(&mut RecoveredChunk)| -> Result<R, BatchError> {
        let mut rec: RecoveredBatch = h.store.recovered(&h.chunks);
        let retry = rec.chunks.iter_mut().find(|c| c.retry).unwrap();
        edit(retry);
        block_on(Runner::recover(
            h.store.clone(),
            h.core.clone(),
            setup(&h, 1),
            rec,
        ))
    };
    assert!(build(&|_| {}).is_ok());
    // Labels that do not add up, rows out of order, no rows, a number that does not rise.
    assert!(build(&|c| c.chunk.labels += 1).is_err());
    assert!(build(&|c| c.chunk.rows.reverse()).is_err());
    assert!(build(&|c| c.chunk.rows[0] = 0).is_err());
    assert!(build(&|c| c.chunk.chunk_no = 2).is_err());
    assert!(build(&|c| c.attempts.pop().map(drop).unwrap_or(())).is_err());
    assert!(build(&|c| c.superseded.clear()).is_err());
    // A planned chunk may not claim to be a retry chunk's shape: rows must still ascend there.
    let mut rec = h.store.recovered(&h.chunks);
    rec.chunks[0].chunk.rows.reverse();
    assert!(
        block_on(Runner::recover(
            h.store.clone(),
            h.core.clone(),
            setup(&h, 1),
            rec
        ))
        .is_err()
    );
}

#[test]
fn setups_with_a_bad_chunk_size_or_attempt_cap_are_refused() {
    let h = harness(2, 1, 2);
    for (edit, field) in [
        (
            (|s: &mut RunnerSetup| s.chunk_size = 0) as fn(&mut RunnerSetup),
            "chunk_size",
        ),
        (|s| s.chunk_size = 1001, "chunk_size"),
        (|s| s.max_attempts = 0, "max_attempts"),
    ] {
        let mut s = setup(&h, 1);
        edit(&mut s);
        let e = Runner::new(
            h.store.clone(),
            h.core.clone(),
            s,
            h.chunks.clone(),
            BatchState::Running,
        )
        .unwrap_err();
        assert!(
            matches!(e, BatchError::InvalidSpec { field: f } if f == field),
            "{field}"
        );
    }
}

#[test]
fn retry_errors_and_reports_carry_no_values() {
    for e in [
        BatchError::NotResumable,
        BatchError::InvalidSpec { field: "repin_now" },
        BatchError::InvalidState {
            op: "retry_failed",
            state: BatchState::Running,
        },
    ] {
        let text = format!("{e} {e:?}");
        assert!(!text.contains("owner"), "{text}");
    }
    let (_, r) = partly_failed();
    let text = format!("{r:?}");
    assert!(text.starts_with("Runner") && !text.contains("NB-"));
}
