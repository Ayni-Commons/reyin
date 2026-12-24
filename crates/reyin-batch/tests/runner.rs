//! Tests of the runner: window, submit-once under restart at every step, pause, cancel,
//! resume and recovery. No printer and no core: the doubles of the `test-util` feature.
#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use reyin_batch::testing::{Failpoints, MemStore, SimCore};
use reyin_batch::{
    BatchError, BatchId, BatchPauseReason, BatchState, Chunk, ChunkKey, Doubt, Lane, PlannedRow,
    RecoveredBatch, ResumeFrom, RowState, Runner, RunnerSetup, SkipReason, plan_chunks,
};
use reyin_model::ErrorCode;
use reyin_model::event::{JobState, PauseReason};
use reyin_model::status::StateReason;
use time::macros::datetime;

type R = Runner<MemStore, SimCore>;

fn block_on<F: Future>(f: F) -> F::Output {
    let mut f = pin!(f);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

const START: i64 = 1000;

struct H {
    fp: Failpoints,
    core: SimCore,
    store: MemStore,
    chunks: Vec<Chunk>,
    id: BatchId,
}

fn harness(rows: u32, copies: u32, chunk_size: u32, state: BatchState) -> H {
    let planned: Vec<PlannedRow> = (1..=rows).map(|n| PlannedRow::new(n, 10)).collect();
    harness_with(&planned, copies, chunk_size, state)
}

fn harness_with(planned: &[PlannedRow], copies: u32, chunk_size: u32, state: BatchState) -> H {
    let chunks = plan_chunks(planned, copies, chunk_size).unwrap();
    let fp = Failpoints::new();
    H {
        core: SimCore::new(fp.clone(), START),
        store: MemStore::new(fp.clone(), state, &chunks),
        fp,
        chunks,
        id: BatchId::new(),
    }
}

fn setup(h: &H, window: u8) -> RunnerSetup {
    let mut s = RunnerSetup::new(h.id.clone(), datetime!(2024-06-01 12:00 UTC), true, false);
    s.window = window;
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

/// Drive and print until the batch is finished or paused; returns the first error.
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

fn states(r: &R) -> Vec<RowState> {
    r.rows().map(|(_, s)| s).collect()
}

// ---- window -----------------------------------------------------------------------------

#[test]
fn window_bounds_the_chunks_in_flight() {
    for window in 1u8..=4 {
        let h = harness(20, 1, 2, BatchState::Running);
        let mut r = runner(&h, window, BatchState::Running);
        let o = block_on(r.drive()).unwrap();
        assert_eq!(o.submitted, u32::from(window));
        assert_eq!(o.in_flight, u32::from(window));
        let mut max = o.in_flight;
        for _ in 0..1_000 {
            h.core.advance(1);
            let o = block_on(r.drive()).unwrap();
            max = max.max(o.in_flight);
            if r.state().is_finished() {
                break;
            }
        }
        assert_eq!(max, u32::from(window), "window {window}");
        assert_eq!(r.state(), BatchState::Completed);
        assert!(states(&r).iter().all(|s| *s == RowState::Printed));
        for c in &h.chunks {
            assert_eq!(h.core.submit_calls(c.chunk_no), 1);
        }
    }
}

#[test]
fn window_outside_one_to_four_is_refused() {
    let h = harness(4, 1, 2, BatchState::Running);
    for w in [0u8, 5, 255] {
        let r = Runner::new(
            h.store.clone(),
            h.core.clone(),
            setup(&h, w),
            h.chunks.clone(),
            BatchState::Running,
        );
        assert!(matches!(
            r,
            Err(BatchError::InvalidSpec { field: "window" })
        ));
    }
    // No chunk, no rows, no batch; and a state a new batch cannot start in.
    let r = Runner::new(
        h.store.clone(),
        h.core.clone(),
        setup(&h, 2),
        Vec::new(),
        BatchState::Running,
    );
    assert!(matches!(r, Err(BatchError::InvalidSpec { field: "rows" })));
    let r = Runner::new(
        h.store.clone(),
        h.core.clone(),
        setup(&h, 2),
        h.chunks.clone(),
        BatchState::Paused,
    );
    assert!(matches!(r, Err(BatchError::InvalidSpec { field: "state" })));
}

#[test]
fn nothing_is_submitted_while_pending_until_released() {
    let h = harness(6, 1, 2, BatchState::Pending);
    let mut r = runner(&h, 2, BatchState::Pending);
    let o = block_on(r.drive()).unwrap();
    assert_eq!((o.submitted, h.core.jobs()), (0, 0));
    assert_eq!(h.store.state(), BatchState::Pending);
    block_on(r.release()).unwrap();
    block_on(r.release()).unwrap(); // a double click is not an error
    assert_eq!(run(&mut r, &h.core, 3).unwrap(), BatchState::Completed);
    assert_eq!(h.store.state(), BatchState::Completed);
}

// ---- pause and resume ------------------------------------------------------------------

#[test]
fn pause_stops_submissions_and_resume_continues_in_order() {
    let h = harness(12, 1, 2, BatchState::Running);
    let mut r = runner(&h, 2, BatchState::Running);
    block_on(r.drive()).unwrap();
    block_on(r.pause()).unwrap();
    block_on(r.pause()).unwrap();
    assert_eq!(h.store.state(), BatchState::Paused);
    assert_eq!(h.store.pause_reason(), Some(BatchPauseReason::User));
    // Chunks already in core finish; nothing new is submitted.
    h.core.run_all();
    for _ in 0..5 {
        let o = block_on(r.drive()).unwrap();
        assert_eq!(o.submitted, 0);
    }
    assert_eq!(h.core.jobs(), 2);
    assert_eq!(r.counts().printed, 4);
    assert_eq!(r.counts().pending, 8);
    block_on(r.resume()).unwrap();
    block_on(r.resume()).unwrap();
    assert_eq!(run(&mut r, &h.core, 5).unwrap(), BatchState::Completed);
    let printed: Vec<u32> = h.core.printed().iter().map(|l| l.row_no).collect();
    assert_eq!(printed, (1..=12).collect::<Vec<_>>());
}

#[test]
fn controls_refused_where_the_table_has_no_cell() {
    let h = harness(2, 1, 2, BatchState::Pending);
    let mut r = runner(&h, 2, BatchState::Pending);
    assert!(matches!(
        block_on(r.pause()),
        Err(BatchError::InvalidState { op: "pause", .. })
    ));
    assert!(matches!(
        block_on(r.resume()),
        Err(BatchError::InvalidState { op: "resume", .. })
    ));
    block_on(r.release()).unwrap();
    assert_eq!(run(&mut r, &h.core, 9).unwrap(), BatchState::Completed);
    assert!(block_on(r.pause()).is_err());
    assert!(block_on(r.cancel()).is_err());
}

#[test]
fn a_printer_pause_pauses_the_batch_and_the_batch_returns_when_core_does() {
    let h = harness(8, 1, 2, BatchState::Running);
    let mut r = runner(&h, 2, BatchState::Running);
    block_on(r.drive()).unwrap();
    h.core.advance(1);
    let reason = PauseReason::Offline;
    h.core.pause_job(1, reason.clone());
    block_on(r.drive()).unwrap();
    assert_eq!(r.state(), BatchState::Paused);
    assert_eq!(
        r.pause_reason(),
        Some(&BatchPauseReason::Printer { reason })
    );
    let jobs = h.core.jobs();
    for _ in 0..3 {
        block_on(r.drive()).unwrap();
    }
    assert_eq!(h.core.jobs(), jobs, "no new chunk while paused");
    h.core.resume_job(1);
    block_on(r.drive()).unwrap();
    assert_eq!(r.state(), BatchState::Running);
    assert_eq!(run(&mut r, &h.core, 3).unwrap(), BatchState::Completed);
}

#[test]
fn a_person_pause_is_not_undone_by_the_printer_coming_back() {
    let h = harness(8, 1, 2, BatchState::Running);
    let mut r = runner(&h, 2, BatchState::Running);
    block_on(r.drive()).unwrap();
    h.core.pause_job(1, PauseReason::Offline);
    block_on(r.drive()).unwrap();
    block_on(r.pause()).unwrap();
    h.core.resume_job(1);
    block_on(r.drive()).unwrap();
    assert_eq!(r.state(), BatchState::Paused);
    assert_eq!(r.pause_reason(), Some(&BatchPauseReason::User));
}

#[test]
fn resume_continues_a_job_core_holds_after_paper_out() {
    // Core's default resume policy (`Ask`) keeps a job paused after a printer fault until a
    // person says continue, even once the printer is back. The batch's resume says it.
    let h = harness(8, 1, 2, BatchState::Running);
    let mut r = runner(&h, 2, BatchState::Running);
    block_on(r.drive()).unwrap();
    h.core.advance(1);
    let out = PauseReason::Printer {
        reasons: vec![StateReason::MediaEmpty],
    };
    h.core.pause_job(1, out);
    block_on(r.drive()).unwrap();
    assert_eq!(r.state(), BatchState::Paused);
    block_on(r.resume()).unwrap();
    assert_eq!(h.core.resumes(), vec![(1, ResumeFrom::FirstUnconfirmed)]);
    assert_eq!(h.core.job_state(1), Some(JobState::Processing));
    assert_eq!(run(&mut r, &h.core, 5).unwrap(), BatchState::Completed);
    let printed: Vec<u32> = h.core.printed().iter().map(|l| l.row_no).collect();
    assert_eq!(
        printed,
        (1..=8).collect::<Vec<_>>(),
        "every row once, in order"
    );
}

#[test]
fn resume_leaves_a_printer_pause_with_a_doubtful_label_to_the_person() {
    let h = harness(8, 1, 2, BatchState::Running);
    let mut r = runner(&h, 2, BatchState::Running);
    block_on(r.drive()).unwrap();
    h.core.advance(1);
    // One label went to the printer and was never confirmed, then the printer reported a fault.
    h.core.doubt_last_label(1);
    h.core.pause_job(1, PauseReason::Offline);
    block_on(r.drive()).unwrap();
    assert_eq!(r.state(), BatchState::Paused);
    let printed = h.core.printed().len();
    let rows = h.store.rows();
    block_on(r.resume()).unwrap();
    assert!(
        h.core.resumes().is_empty(),
        "a doubtful label is never sent again by resume"
    );
    assert_eq!(h.core.printed().len(), printed, "nothing printed");
    assert_eq!(h.store.rows(), rows, "no row changed");
    block_on(r.drive()).unwrap();
    assert_eq!(
        r.state(),
        BatchState::Paused,
        "the waiting job pauses the batch again"
    );
}

#[test]
fn resume_returns_core_refusal_when_the_printer_is_not_ready() {
    let h = harness(8, 1, 2, BatchState::Running);
    let mut r = runner(&h, 2, BatchState::Running);
    block_on(r.drive()).unwrap();
    h.core.advance(1);
    h.core.pause_job(1, PauseReason::Offline);
    block_on(r.drive()).unwrap();
    h.core.reject_resumes(ErrorCode::EPrinterOffline);
    assert!(block_on(r.resume()).is_err());
    assert_eq!(r.state(), BatchState::Paused, "the batch stays paused");
    assert_eq!(h.store.state(), BatchState::Paused);
}

// ---- cancel -----------------------------------------------------------------------------

#[test]
fn cancel_mid_window_prints_nothing_more_and_never_skips_the_row_in_flight() {
    // 5 chunks of 2 rows x 2 copies; window 2.
    let h = harness(10, 2, 2, BatchState::Running);
    let mut r = runner(&h, 2, BatchState::Running);
    block_on(r.drive()).unwrap();
    h.core.advance(3); // row 1 printed, row 2 has one of two labels confirmed
    block_on(r.drive()).unwrap();
    let before = h.core.printed().len();
    block_on(r.cancel()).unwrap();
    block_on(r.cancel()).unwrap(); // idempotent
    assert_eq!(r.state(), BatchState::Canceled);
    assert_eq!(h.store.state(), BatchState::Canceled);
    h.core.run_all();
    assert_eq!(
        h.core.printed().len(),
        before,
        "nothing prints after cancel"
    );
    let rows = h.store.rows();
    assert_eq!(rows[&1], RowState::Printed);
    assert_eq!(rows[&2], RowState::Interrupted, "possibly in flight");
    // The second job never printed a label; its first row is doubtful, the rest are not.
    assert_eq!(rows[&4], RowState::Skipped(SkipReason::Canceled));
    // Chunks never submitted are skipped; no row stays active.
    for n in 5..=10 {
        assert_eq!(rows[&n], RowState::Skipped(SkipReason::Canceled), "row {n}");
    }
    assert!(
        rows.values()
            .all(|s| !matches!(s, RowState::Pending | RowState::Queued | RowState::Printing))
    );
    assert_eq!(h.core.jobs(), 2);
    assert!(r.state().is_terminal());
    assert!(block_on(r.drive()).is_ok());
}

#[test]
fn cancel_a_pending_batch_skips_every_row_and_submits_nothing() {
    let h = harness(5, 1, 2, BatchState::Pending);
    let mut r = runner(&h, 2, BatchState::Pending);
    block_on(r.cancel()).unwrap();
    assert_eq!(h.store.state(), BatchState::Canceled);
    assert_eq!(h.core.jobs(), 0);
    assert!(
        h.store
            .rows()
            .values()
            .all(|s| *s == RowState::Skipped(SkipReason::Canceled))
    );
}

#[test]
fn cancel_while_paused_and_after_a_recorded_chunk_without_a_job() {
    let h = harness(4, 1, 2, BatchState::Running);
    let mut r = runner(&h, 1, BatchState::Running);
    block_on(r.drive()).unwrap();
    block_on(r.pause()).unwrap();
    block_on(r.cancel()).unwrap();
    assert_eq!(r.state(), BatchState::Canceled);
    assert_eq!(h.store.rows()[&3], RowState::Skipped(SkipReason::Canceled));
}

// ---- submit errors (BAT-47) --------------------------------------------------------------

#[test]
fn a_refused_chunk_fails_its_rows_and_three_in_a_row_pause_the_batch() {
    let h = harness(10, 1, 2, BatchState::Running);
    let mut r = runner(&h, 4, BatchState::Running);
    h.core.reject_next_submits(3, ErrorCode::EDocumentTooLarge);
    block_on(r.drive()).unwrap();
    assert_eq!(r.state(), BatchState::Paused);
    assert_eq!(r.pause_reason(), Some(&BatchPauseReason::Error));
    let rows = h.store.rows();
    for n in 1..=6 {
        assert_eq!(rows[&n], RowState::Failed(ErrorCode::EDocumentTooLarge));
    }
    assert_eq!(h.core.jobs(), 0);
    block_on(r.resume()).unwrap();
    assert_eq!(
        run(&mut r, &h.core, 4).unwrap(),
        BatchState::CompletedWithFailures
    );
    assert_eq!(r.counts().printed, 4);
    assert_eq!(r.counts().failed, 6);
    for c in &h.chunks {
        assert!(h.core.submit_calls(c.chunk_no) <= 1);
    }
}

#[test]
fn a_success_resets_the_failure_streak() {
    let h = harness(10, 1, 2, BatchState::Running);
    let mut r = runner(&h, 4, BatchState::Running);
    h.core.reject_next_submits(2, ErrorCode::EDocumentTooLarge);
    block_on(r.drive()).unwrap();
    assert_eq!(r.state(), BatchState::Running);
}

#[test]
fn when_core_cannot_be_asked_the_chunk_is_not_resent_blindly() {
    let h = harness(4, 1, 2, BatchState::Running);
    let mut r = runner(&h, 1, BatchState::Running);
    h.core.reject_next_submits(1, ErrorCode::EJournal);
    h.core.fail_next_lookups(1);
    assert!(block_on(r.drive()).is_err());
    assert_eq!(r.state(), BatchState::Paused);
    assert_eq!(
        h.store.rows()[&1],
        RowState::Queued,
        "recorded, outcome unknown"
    );
    block_on(r.resume()).unwrap();
    assert_eq!(run(&mut r, &h.core, 3).unwrap(), BatchState::Completed);
    // The rejected call created nothing; exactly one job per chunk exists.
    assert_eq!(h.core.jobs(), h.chunks.len());
    let printed = h.core.printed();
    assert_eq!(printed.len(), 4);
}

// ---- restart at every step -----------------------------------------------------------------

/// Run a whole batch with a crash at call `step` (before or after its effect), rebuild the
/// runner from the journal, resume, and check the end state. Returns the calls a clean run
/// makes (for the caller to size the loop) when no crash was planned.
fn crash_scenario(
    rows: u32,
    copies: u32,
    chunk_size: u32,
    window: u8,
    crash: Option<(usize, bool)>,
) -> usize {
    let h = harness(rows, copies, chunk_size, BatchState::Running);
    if let Some((step, after)) = crash {
        h.fp.crash_at(step, after);
    }
    let mut r = runner(&h, window, BatchState::Running);
    let first = run(&mut r, &h.core, 2);
    let steps = h.fp.steps();
    let mut crashed = false;
    if first.is_err() {
        crashed = true;
        assert!(h.fp.crashed());
    }
    let mut r = if crashed || h.fp.crashed() {
        drop(r);
        h.fp.revive();
        let mut r2 = recover(&h, window).unwrap();
        // A restart never prints by itself.
        if !r2.state().is_finished() {
            assert_eq!(r2.state(), BatchState::Paused, "{crash:?}");
            assert_eq!(r2.pause_reason(), Some(&BatchPauseReason::Restart));
            block_on(r2.resume()).unwrap();
        }
        r2
    } else {
        r
    };
    assert_eq!(
        run(&mut r, &h.core, 2).unwrap(),
        BatchState::Completed,
        "{crash:?}"
    );
    assert_eq!(h.store.state(), BatchState::Completed);
    // Every chunk went to core at most once, and exactly one job exists for each.
    for c in &h.chunks {
        assert_eq!(
            h.core.submit_calls(c.chunk_no),
            1,
            "{crash:?} chunk {}",
            c.chunk_no
        );
    }
    assert_eq!(h.core.jobs(), h.chunks.len());
    // No label printed twice, none missing; counters follow print order record-major.
    let printed = h.core.printed();
    let mut seen = BTreeSet::new();
    for l in &printed {
        assert!(
            seen.insert((l.row_no, l.copy)),
            "{crash:?} printed twice {l:?}"
        );
    }
    assert_eq!(printed.len() as u32, rows * copies, "{crash:?}");
    for (i, l) in printed.iter().enumerate() {
        assert_eq!(l.counter, START + i as i64, "{crash:?}");
        assert_eq!(l.row_no, i as u32 / copies + 1);
        assert_eq!(l.copy, i as u32 % copies);
    }
    assert!(
        h.store.rows().values().all(|s| *s == RowState::Printed),
        "{crash:?}"
    );
    steps
}

#[test]
fn submit_once_under_restart_at_every_step() {
    for (rows, copies, chunk_size, window) in [
        (5u32, 1u32, 2u32, 1u8),
        (5, 1, 2, 2),
        (4, 3, 2, 2),
        (3, 2, 1, 3),
    ] {
        let total = crash_scenario(rows, copies, chunk_size, window, None);
        assert!(total > 10);
        for step in 1..=total + 2 {
            for after in [false, true] {
                crash_scenario(rows, copies, chunk_size, window, Some((step, after)));
            }
        }
    }
}

#[test]
fn restart_without_a_crash_keeps_the_submitted_chunk_and_never_resubmits() {
    let h = harness(6, 1, 2, BatchState::Running);
    let mut r = runner(&h, 2, BatchState::Running);
    block_on(r.drive()).unwrap();
    h.core.advance(1);
    drop(r);
    let mut r = recover(&h, 2).unwrap();
    assert_eq!(r.state(), BatchState::Paused);
    assert_eq!(h.core.jobs(), 2);
    assert_eq!(h.store.rows()[&1], RowState::Printed);
    block_on(r.resume()).unwrap();
    assert_eq!(run(&mut r, &h.core, 5).unwrap(), BatchState::Completed);
    assert_eq!(h.core.printed().len(), 6);
    for c in &h.chunks {
        assert_eq!(h.core.submit_calls(c.chunk_no), 1);
    }
}

#[test]
fn auto_resume_keeps_a_running_batch_running() {
    let h = harness(4, 1, 2, BatchState::Running);
    let mut r = runner(&h, 1, BatchState::Running);
    block_on(r.drive()).unwrap();
    drop(r);
    let mut s = setup(&h, 1);
    s.auto_resume = true;
    let mut r = block_on(Runner::recover(
        h.store.clone(),
        h.core.clone(),
        s,
        h.store.recovered(&h.chunks),
    ))
    .unwrap();
    assert_eq!(r.state(), BatchState::Running);
    assert_eq!(run(&mut r, &h.core, 4).unwrap(), BatchState::Completed);
}

#[test]
fn a_doubtful_row_after_restart_is_left_to_a_person_and_nothing_is_resent() {
    let h = harness(6, 1, 3, BatchState::Running);
    let mut r = runner(&h, 2, BatchState::Running);
    block_on(r.drive()).unwrap();
    h.core.advance(1);
    h.core.restart_with_doubt();
    drop(r);
    let mut r = recover(&h, 2).unwrap();
    assert_eq!(r.state(), BatchState::Paused);
    assert_eq!(r.pause_reason(), Some(&BatchPauseReason::Restart));
    let rows = h.store.rows();
    assert_eq!(rows[&1], RowState::Printed);
    assert_eq!(rows[&2], RowState::Interrupted);
    block_on(r.resume()).unwrap();
    block_on(r.drive()).unwrap();
    assert_eq!(
        h.core.printed().len(),
        1,
        "the doubtful label is not reprinted"
    );
    assert_eq!(h.store.rows()[&2], RowState::Interrupted);
    for c in &h.chunks {
        assert!(h.core.submit_calls(c.chunk_no) <= 1);
    }
    // A person can still stop the batch; the doubtful row stays doubtful.
    block_on(r.cancel()).unwrap();
    assert_eq!(r.state(), BatchState::Canceled);
    assert_eq!(h.store.rows()[&2], RowState::Interrupted);
    assert_eq!(h.store.rows()[&1], RowState::Printed);
}

/// A batch whose first chunk waits for a person with nothing doubtful (a restart before its
/// first label was counted; core reports it as paused `HostRestarted`), recovered and resumed once: `Paused` for the job.
fn waiting_with_empty_range() -> (H, R) {
    let h = harness(6, 1, 3, BatchState::Running);
    let mut r = runner(&h, 2, BatchState::Running);
    block_on(r.drive()).unwrap();
    h.core.restart_before_first_label(1);
    drop(r);
    let mut r = recover(&h, 2).unwrap();
    assert_eq!(r.state(), BatchState::Paused);
    block_on(r.resume()).unwrap();
    block_on(r.drive()).unwrap();
    assert_eq!(r.state(), BatchState::Paused, "the job still waits");
    assert!(h.core.printed().is_empty());
    assert!(h.core.resumes().is_empty());
    (h, r)
}

#[test]
fn an_empty_doubtful_range_is_resolved_by_a_persons_call_and_sends_once() {
    let (h, mut r) = waiting_with_empty_range();
    block_on(r.resolve_interrupted(ResumeFrom::FirstUnconfirmed)).unwrap();
    assert_eq!(h.core.resumes(), vec![(1, ResumeFrom::FirstUnconfirmed)]);
    // No job waits any more, so the batch is running again at once.
    assert_eq!(r.state(), BatchState::Running);
    assert_eq!(run(&mut r, &h.core, 4).unwrap(), BatchState::Completed);
    assert_eq!(h.core.resumes().len(), 1, "exactly one call to core");
    let printed = h.core.printed();
    assert_eq!(printed.len(), 6);
    let mut rows: Vec<u32> = printed.iter().map(|p| p.row_no).collect();
    rows.sort_unstable();
    assert_eq!(rows, vec![1, 2, 3, 4, 5, 6], "each label printed once");
    assert!(states(&r).iter().all(|s| *s == RowState::Printed));
}

#[test]
fn a_restarted_job_with_labels_in_doubt_is_refused_until_the_range_is_known() {
    let h = harness(6, 1, 3, BatchState::Running);
    let mut r = runner(&h, 2, BatchState::Running);
    block_on(r.drive()).unwrap();
    h.core.advance(1);
    h.core.restart_mid_print(1);
    drop(r);
    let mut r = recover(&h, 2).unwrap();
    block_on(r.resume()).unwrap();
    block_on(r.drive()).unwrap();
    let before = h.core.printed().len();

    // Before the actor's first poll: refused, nothing printed, nothing sent to core.
    let e = block_on(r.resolve_interrupted(ResumeFrom::FirstUnconfirmed)).unwrap_err();
    assert!(matches!(e, BatchError::DoubtNotReady), "{e:?}");
    assert!(h.core.resumes().is_empty());
    assert_eq!(h.core.printed().len(), before, "nothing printed");

    // After the actor builds the range, the normal resolve shows it and resumes.
    h.core.actor_polls(1);
    block_on(r.resolve_interrupted(ResumeFrom::FirstUnconfirmed)).unwrap();
    assert_eq!(h.core.resumes(), vec![(1, ResumeFrom::FirstUnconfirmed)]);
}

/// Chunk 1 cut off mid-print by a restart and chunk 2, not started, held by core at that
/// restart; the batch recovered and the person pressed Continue once.
fn cut_off_with_a_held_chunk_behind() -> (H, R) {
    let h = harness(6, 1, 3, BatchState::Running);
    let mut r = runner(&h, 2, BatchState::Running);
    block_on(r.drive()).unwrap();
    h.core.advance(1);
    h.core.restart_mid_print(1);
    h.core.hold_pending_at_restart();
    drop(r);
    let mut r = recover(&h, 2).unwrap();
    block_on(r.resume()).unwrap();
    block_on(r.drive()).unwrap();
    assert_eq!(h.core.printed().len(), 1);
    (h, r)
}

/// The held chunk behind a cut-off chunk stays held while that chunk waits for a person, also
/// when the cut-off chunk expires and frees the printer: nothing prints by itself.
#[test]
fn a_held_chunk_behind_a_cut_off_chunk_stays_held_when_that_chunk_expires() {
    let (h, mut r) = cut_off_with_a_held_chunk_behind();
    assert!(
        h.core.releases().is_empty(),
        "not released behind a waiting chunk"
    );
    h.core.expire(1);
    for _ in 0..5 {
        block_on(r.drive()).unwrap();
        h.core.advance(10);
    }
    assert_eq!(
        h.core.printed().len(),
        1,
        "nothing printed after the expiry"
    );
    assert_eq!(h.core.job_state(2), Some(JobState::Held));
    // Stop still reaches the held chunk: nothing is left behind in core.
    block_on(r.cancel()).unwrap();
    block_on(r.drive()).unwrap();
    assert_eq!(h.core.job_state(2), Some(JobState::Canceled));
    assert_eq!(h.core.printed().len(), 1);
}

/// A caller learns what the doubtful labels wait for, because `resolve_interrupted` fails alike
/// and `resume` succeeds alike when the choice comes too late and when none is needed.
#[test]
fn doubt_tells_a_choice_in_time_from_one_that_comes_too_late() {
    let (h, mut r) = cut_off_with_a_held_chunk_behind();
    assert_eq!(block_on(r.doubt()).unwrap(), Some(Doubt::NeedsChoice));
    h.core.actor_polls(1);
    assert_eq!(block_on(r.doubt()).unwrap(), Some(Doubt::NeedsChoice));
    h.core.expire(1);
    assert_eq!(block_on(r.doubt()).unwrap(), Some(Doubt::Expired));
    let e = block_on(r.resolve_interrupted(ResumeFrom::FirstUnconfirmed)).unwrap_err();
    assert!(matches!(e, BatchError::InvalidState { .. }), "{e:?}");
    block_on(r.resume()).unwrap();
    block_on(r.drive()).unwrap();
    assert_eq!(block_on(r.doubt()).unwrap(), Some(Doubt::Expired));
    assert_eq!(h.core.printed().len(), 1);
}

/// A printer problem pauses the batch, and its job then waits past the 24 hours core keeps it.
/// That is no sign that the problem is gone: the batch stays paused, says why, and sends nothing by
/// itself. A resume cannot move it either, so the batch pauses again instead of showing that it
/// prints.
#[test]
fn an_expired_job_does_not_lift_a_printer_pause() {
    let h = harness(4, 1, 2, BatchState::Running);
    let mut r = runner(&h, 1, BatchState::Running);
    block_on(r.drive()).unwrap();
    h.core.advance(1);
    h.core.pause_job(1, PauseReason::Offline);
    block_on(r.drive()).unwrap();
    assert_eq!(r.state(), BatchState::Paused);
    h.core.expire(1);
    for _ in 0..3 {
        block_on(r.drive()).unwrap();
        h.core.advance(10);
    }
    let expired = BatchPauseReason::Printer {
        reason: PauseReason::Expired,
    };
    assert_eq!(r.state(), BatchState::Paused);
    assert_eq!(r.pause_reason(), Some(&expired));
    assert_eq!(
        block_on(r.doubt()).unwrap(),
        Some(Doubt::ExpiredUnsent { others: false })
    );
    block_on(r.resume()).unwrap();
    block_on(r.drive()).unwrap();
    assert_eq!(r.state(), BatchState::Paused, "nothing can move");
    assert_eq!(r.pause_reason(), Some(&expired));
    assert_eq!(h.core.printed().len(), 1);
    assert_eq!(h.core.submit_calls(2), 0);
    assert!(h.core.resumes().is_empty() && h.core.releases().is_empty());
}

/// The expired job is then canceled from outside the batch (the command line, say). Its printer
/// problem is still not known to be gone, so the batch stays paused and sends nothing by itself:
/// only a person's resume lifts an expired pause.
#[test]
fn an_expired_job_canceled_elsewhere_does_not_lift_the_pause() {
    let h = harness(4, 1, 2, BatchState::Running);
    let mut r = runner(&h, 1, BatchState::Running);
    block_on(r.drive()).unwrap();
    h.core.advance(1);
    h.core.pause_job(1, PauseReason::Offline);
    block_on(r.drive()).unwrap();
    h.core.expire(1);
    block_on(r.drive()).unwrap();
    let job = *r.chunk_job(1).unwrap();
    block_on(reyin_batch::RunnerHost::cancel_job(&h.core, &job)).unwrap();
    for _ in 0..3 {
        block_on(r.drive()).unwrap();
        h.core.advance(10);
    }
    let expired = BatchPauseReason::Printer {
        reason: PauseReason::Expired,
    };
    assert_eq!(r.state(), BatchState::Paused);
    assert_eq!(r.pause_reason(), Some(&expired));
    assert_eq!(h.core.submit_calls(2), 0, "nothing is sent by itself");
    let rows: Vec<u32> = h.core.printed().iter().map(|p| p.row_no).collect();
    assert_eq!(rows, vec![1]);
}

/// A batch paused for a printer problem, closed for more than a day: its job expired. A restart
/// pause would offer Continue, which could move nothing; the batch says at once why it waits.
#[test]
fn a_restart_after_an_expiry_says_the_batch_expired() {
    let h = harness(4, 1, 2, BatchState::Running);
    let mut r = runner(&h, 1, BatchState::Running);
    block_on(r.drive()).unwrap();
    h.core.advance(1);
    h.core.pause_job(1, PauseReason::Offline);
    block_on(r.drive()).unwrap();
    assert_eq!(r.state(), BatchState::Paused);
    drop(r);
    h.core.hold_pending_at_restart();
    h.core.expire(1);
    let r = recover(&h, 1).unwrap();
    assert_eq!(r.state(), BatchState::Paused);
    assert_eq!(
        r.pause_reason(),
        Some(&BatchPauseReason::Printer {
            reason: PauseReason::Expired,
        })
    );
    assert!(h.core.resumes().is_empty() && h.core.releases().is_empty());
}

/// The same with a window of two: the next part was already in core, and core holds it with the
/// expired one. The batch sends nothing after the expired part on that printer, not even when a
/// person resumes it: those labels would come out after a gap that only a person can fill. Stop
/// still ends the batch and cancels the held part, and no label is sent twice.
#[test]
fn nothing_is_sent_after_an_expired_part_on_its_printer() {
    let h = harness(6, 1, 2, BatchState::Running);
    let mut r = runner(&h, 2, BatchState::Running);
    block_on(r.drive()).unwrap();
    assert_eq!(h.core.jobs(), 2);
    h.core.advance(1);
    h.core.pause_job(1, PauseReason::Offline);
    block_on(r.drive()).unwrap();
    h.core.expire(1);
    for _ in 0..3 {
        block_on(r.drive()).unwrap();
        h.core.advance(10);
    }
    let expired = BatchPauseReason::Printer {
        reason: PauseReason::Expired,
    };
    assert_eq!(r.state(), BatchState::Paused);
    assert_eq!(r.pause_reason(), Some(&expired));
    block_on(r.resume()).unwrap();
    for _ in 0..3 {
        block_on(r.drive()).unwrap();
        h.core.advance(10);
    }
    assert_eq!(r.state(), BatchState::Paused);
    assert_eq!(r.pause_reason(), Some(&expired));
    assert_eq!(h.core.submit_calls(3), 0, "nothing after the gap");
    assert_eq!(
        h.core.job_state(2),
        Some(JobState::Held),
        "core holds the next part"
    );
    assert!(h.core.resumes().is_empty() && h.core.releases().is_empty());
    let rows: Vec<u32> = h.core.printed().iter().map(|p| p.row_no).collect();
    assert_eq!(rows, vec![1]);
    block_on(r.cancel()).unwrap();
    block_on(r.drive()).unwrap();
    assert_eq!(r.state(), BatchState::Canceled);
    assert_eq!(h.core.job_state(2), Some(JobState::Canceled));
    assert_eq!(h.core.submit_calls(2), 1, "each part sent once");
    assert_eq!(h.core.printed().len(), 1);
}

/// Two printers. Printer one's part stopped on a printer problem with no label in doubt and then
/// waited past the 24 hours core keeps it; printer two's part had not started at a restart and is
/// held. Printer two can still print: `doubt` says so, a resume sends its labels once, and nothing
/// of printer one's part is sent again. Then nothing is left that can move, and the batch pauses.
#[test]
fn an_expired_part_with_nothing_in_doubt_leaves_the_other_printer_free() {
    let h = harness(4, 1, 2, BatchState::Running);
    let lanes = BTreeMap::from([(1, Lane::new(0, 0)), (2, Lane::new(1, 0))]);
    let mut r = runner(&h, 1, BatchState::Running).with_lanes(&lanes);
    block_on(r.drive()).unwrap();
    assert_eq!(h.core.jobs(), 2, "one part on each printer");
    h.core.advance(1);
    h.core.pause_job(1, PauseReason::Offline);
    h.core.hold_pending_at_restart();
    h.core.expire(1);
    drop(r);
    let mut rb = h.store.recovered(&h.chunks);
    for c in &mut rb.chunks {
        c.lane = lanes[&c.chunk.chunk_no];
    }
    let mut r = block_on(Runner::recover(
        h.store.clone(),
        h.core.clone(),
        setup(&h, 1),
        rb,
    ))
    .unwrap();
    assert_eq!(r.state(), BatchState::Paused);
    assert_eq!(
        block_on(r.doubt()).unwrap(),
        Some(Doubt::ExpiredUnsent { others: true })
    );
    block_on(r.resume()).unwrap();
    assert_eq!(h.core.releases(), vec![2]);
    run(&mut r, &h.core, 10).unwrap();
    let rows: Vec<u32> = h.core.printed().iter().map(|p| p.row_no).collect();
    assert_eq!(rows, vec![1, 3, 4], "printer two's labels, once");
    assert_eq!(r.state(), BatchState::Paused);
    assert_eq!(
        block_on(r.doubt()).unwrap(),
        Some(Doubt::ExpiredUnsent { others: false })
    );
    assert!(h.core.resumes().is_empty());
    block_on(r.cancel()).unwrap();
    block_on(r.drive()).unwrap();
    assert_eq!(r.state(), BatchState::Canceled);
}

/// The doubtful label of a job that ended waits for nothing: the batch goes on without it.
#[test]
fn doubt_of_a_job_that_ended_needs_no_choice() {
    let h = harness(6, 1, 3, BatchState::Running);
    let mut r = runner(&h, 1, BatchState::Running);
    assert_eq!(block_on(r.doubt()).unwrap(), None);
    block_on(r.drive()).unwrap();
    h.core.advance(1);
    h.core.fail_job(1, ErrorCode::EPrinterOffline);
    block_on(r.drive()).unwrap();
    block_on(r.pause()).unwrap();
    assert_eq!(block_on(r.doubt()).unwrap(), Some(Doubt::Ended));
}

/// With a wider window after the restart, no later chunk is sent ahead of the held one either,
/// also once the cut-off chunk expires and the batch carries on.
#[test]
fn no_later_chunk_overtakes_a_held_chunk() {
    let h = harness(9, 1, 3, BatchState::Running);
    let mut r = runner(&h, 2, BatchState::Running);
    block_on(r.drive()).unwrap();
    h.core.advance(1);
    h.core.restart_mid_print(1);
    h.core.hold_pending_at_restart();
    drop(r);
    let mut r = recover(&h, 3).unwrap();
    block_on(r.resume()).unwrap();
    h.core.expire(1);
    for _ in 0..5 {
        block_on(r.drive()).unwrap();
        h.core.advance(10);
    }
    assert_eq!(h.core.submit_calls(3), 0, "chunk 3 waits behind chunk 2");
    assert_eq!(h.core.printed().len(), 1);
}

/// Once the person settles the cut-off chunk, the held chunk behind it is released without a
/// second Continue, and every label prints once.
#[test]
fn a_held_chunk_is_released_once_the_cut_off_chunk_is_settled() {
    let (h, mut r) = cut_off_with_a_held_chunk_behind();
    h.core.actor_polls(1);
    block_on(r.resolve_interrupted(ResumeFrom::Skip)).unwrap();
    run(&mut r, &h.core, 10).unwrap();
    assert_eq!(h.core.releases(), vec![2]);
    let mut rows: Vec<u32> = h.core.printed().iter().map(|p| p.row_no).collect();
    rows.sort_unstable();
    assert_eq!(
        rows,
        vec![1, 3, 4, 5, 6],
        "each once; the skipped label is not sent"
    );
}

#[test]
fn an_empty_doubtful_range_refuses_skip_and_label() {
    let (h, mut r) = waiting_with_empty_range();
    for from in [ResumeFrom::Skip, ResumeFrom::Label(1), ResumeFrom::Label(3)] {
        let e = block_on(r.resolve_interrupted(from)).unwrap_err();
        assert!(
            matches!(e, BatchError::InvalidSpec { field: "from" }),
            "{from:?}: {e:?}"
        );
        assert!(h.core.resumes().is_empty(), "{from:?} sent nothing");
    }
    assert!(h.core.printed().is_empty());
    assert_eq!(r.state(), BatchState::Paused);
}

#[test]
fn skip_resolves_the_doubtful_chunk_and_leaves_the_empty_range_chunk_waiting() {
    // Two chunks in flight: chunk 1 is cut off mid-print (a real doubtful label), chunk 2
    // before its first label was counted (an empty range).
    let h = harness(6, 1, 3, BatchState::Running);
    let mut r = runner(&h, 2, BatchState::Running);
    block_on(r.drive()).unwrap();
    h.core.advance(1);
    h.core.restart_with_doubt();
    h.core.restart_before_first_label(2);
    drop(r);
    let mut r = recover(&h, 2).unwrap();
    block_on(r.resume()).unwrap();
    block_on(r.drive()).unwrap();
    assert_eq!(r.state(), BatchState::Paused);
    assert_eq!(h.store.rows()[&2], RowState::Interrupted);

    // `Skip` fits the first chunk only: it is resolved, the second keeps waiting.
    block_on(r.resolve_interrupted(ResumeFrom::Skip)).unwrap();
    assert_eq!(h.core.resumes(), vec![(1, ResumeFrom::Skip)]);
    assert_eq!(r.state(), BatchState::Paused, "chunk 2 still waits");
    assert!(
        h.core.printed().iter().all(|p| p.chunk_no != 2),
        "nothing was sent for the empty-range chunk"
    );
    // `Label(n)` is the same; with nothing left that can take it, the call is refused.
    let e = block_on(r.resolve_interrupted(ResumeFrom::Label(1))).unwrap_err();
    assert!(
        matches!(e, BatchError::InvalidSpec { field: "from" }),
        "{e:?}"
    );
    assert_eq!(h.core.resumes().len(), 1);

    // The person's `FirstUnconfirmed` then continues the second chunk, once.
    block_on(r.resolve_interrupted(ResumeFrom::FirstUnconfirmed)).unwrap();
    assert_eq!(
        h.core.resumes(),
        vec![(1, ResumeFrom::Skip), (2, ResumeFrom::FirstUnconfirmed)]
    );
}

#[test]
fn resume_and_drive_never_resume_a_job_waiting_for_a_person() {
    let (h, mut r) = waiting_with_empty_range();
    for _ in 0..5 {
        block_on(r.resume()).unwrap();
        block_on(r.drive()).unwrap();
        h.core.advance(10);
    }
    assert!(h.core.resumes().is_empty());
    assert!(h.core.printed().is_empty(), "nothing prints by itself");
}

#[test]
fn a_second_resume_pauses_again_while_a_job_waits_for_a_person() {
    let (h, mut r) = waiting_with_empty_range();
    // `waiting_with_empty_range` resumed once and the round paused again; a second and
    // third resume must do the same, never `Running` beside a paused job.
    for _ in 0..2 {
        block_on(r.resume()).unwrap();
        assert_eq!(r.state(), BatchState::Running);
        block_on(r.drive()).unwrap();
        assert_eq!(r.state(), BatchState::Paused);
    }
    assert!(h.core.resumes().is_empty());
}

#[test]
fn resolve_interrupted_without_a_waiting_job_is_still_invalid_state() {
    let h = harness(6, 1, 3, BatchState::Running);
    let mut r = runner(&h, 2, BatchState::Running);
    block_on(r.drive()).unwrap();
    // Jobs run normally: none waits for a person.
    for from in [
        ResumeFrom::FirstUnconfirmed,
        ResumeFrom::Skip,
        ResumeFrom::Label(2),
    ] {
        let e = block_on(r.resolve_interrupted(from)).unwrap_err();
        assert!(matches!(e, BatchError::InvalidState { .. }), "{e:?}");
    }
    // A job paused for the printer, not for a person, is not resolved either.
    h.core.pause_job(1, PauseReason::Offline);
    let e = block_on(r.resolve_interrupted(ResumeFrom::FirstUnconfirmed)).unwrap_err();
    assert!(matches!(e, BatchError::InvalidState { .. }), "{e:?}");
    assert!(h.core.resumes().is_empty());
}

#[test]
fn a_batch_with_secrets_is_not_resumed_after_a_restart() {
    let h = harness(6, 1, 2, BatchState::Running);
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
    let calls: u32 = h
        .chunks
        .iter()
        .map(|c| h.core.submit_calls(c.chunk_no))
        .sum();
    let r = block_on(Runner::recover(
        h.store.clone(),
        h.core.clone(),
        s,
        h.store.recovered(&h.chunks),
    ))
    .unwrap();
    assert_eq!(r.state(), BatchState::CompletedWithFailures);
    let rows = h.store.rows();
    assert_eq!(rows[&1], RowState::Printed);
    assert!(rows.range(2..).all(|(_, s)| *s == RowState::Interrupted));
    let after: u32 = h
        .chunks
        .iter()
        .map(|c| h.core.submit_calls(c.chunk_no))
        .sum();
    assert_eq!(calls, after, "nothing is submitted again");
}

#[test]
fn a_job_core_no_longer_knows_makes_its_rows_doubtful_not_resent() {
    let h = harness(2, 1, 2, BatchState::Running);
    let mut r = runner(&h, 1, BatchState::Running);
    block_on(r.drive()).unwrap();
    drop(r);
    // A journal that names a job core never had (pruned): the outcome is unknown.
    let mut rec: RecoveredBatch = h.store.recovered(&h.chunks);
    let bogus = reyin_model::ids::JobId(ulid::Ulid(999));
    rec = RecoveredBatch::new(
        rec.state,
        rec.pause_reason,
        h.chunks
            .iter()
            .map(|c| {
                reyin_batch::RecoveredChunk::new(
                    c.clone(),
                    Some(bogus),
                    vec![RowState::Queued; c.rows.len()],
                )
            })
            .collect(),
    );
    let r = block_on(Runner::recover(
        h.store.clone(),
        h.core.clone(),
        setup(&h, 1),
        rec,
    ))
    .unwrap();
    assert!(r.rows().all(|(_, s)| s == RowState::Interrupted));
}

// ---- keys, copies and counters -----------------------------------------------------------

#[test]
fn the_chunk_key_comes_from_ids_only() {
    let b = BatchId::new();
    let k = ChunkKey::new(&b, 7);
    assert_eq!(k, ChunkKey::new(&b, 7));
    assert_ne!(k, ChunkKey::new(&b, 8));
    assert_ne!(k, ChunkKey::new(&BatchId::new(), 7));
    assert!(k.as_str().len() <= 128);
    assert!(
        k.as_str()
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == ':' || c == '-')
    );
}

/// Core hands out one counter value per label when it accepts a chunk: record major, the
/// copies of a row adjacent, continuing across chunks (the `SEQ-000001, SEQ-000004`
/// pattern is that sequence with a counter step of 3).
#[test]
fn copies_counter_values_per_copy_across_chunks() {
    let h = harness(7, 3, 2, BatchState::Running);
    let mut r = runner(&h, 2, BatchState::Running);
    assert_eq!(run(&mut r, &h.core, 4).unwrap(), BatchState::Completed);
    let printed = h.core.printed();
    assert_eq!(printed.len(), 21);
    for row in 1..=7u32 {
        let own: Vec<i64> = printed
            .iter()
            .filter(|l| l.row_no == row)
            .map(|l| l.counter)
            .collect();
        let first = START + i64::from((row - 1) * 3);
        assert_eq!(own, [first, first + 1, first + 2], "row {row}");
    }
}

#[test]
fn rows_with_their_own_quantity_follow_the_label_boundaries() {
    let planned = [
        PlannedRow::new(1, 5).with_copies(5),
        PlannedRow::new(2, 5).with_copies(1),
        PlannedRow::new(3, 5).with_copies(2),
    ];
    let h = harness_with(&planned, 1, 10, BatchState::Running);
    assert_eq!(h.chunks.len(), 1);
    let mut r = runner(&h, 1, BatchState::Running);
    block_on(r.drive()).unwrap();
    h.core.advance(5);
    block_on(r.drive()).unwrap();
    assert_eq!(
        states(&r),
        [RowState::Printed, RowState::Printing, RowState::Queued]
    );
    h.core.advance(1);
    block_on(r.drive()).unwrap();
    assert_eq!(
        states(&r),
        [RowState::Printed, RowState::Printed, RowState::Printing]
    );
    assert_eq!(run(&mut r, &h.core, 9).unwrap(), BatchState::Completed);
}

#[test]
fn runner_debug_and_errors_carry_no_values() {
    let h = harness(2, 1, 2, BatchState::Running);
    let r = runner(&h, 1, BatchState::Running);
    let text = format!("{r:?}");
    assert!(text.starts_with("Runner"));
    let e = BatchError::InvalidState {
        op: "pause",
        state: BatchState::Pending,
    };
    assert!(!e.to_string().contains("row"));
}

// ---- further cases ------------------------------------------------------------------------

/// A batch journaled `Paused(Printer)` must stay paused after a restart, with a crash at
/// every call of the run, and nothing is submitted without an explicit resume.
#[test]
fn a_printer_pause_never_resumes_itself_after_a_restart() {
    for after in [false, true] {
        for step in 1..=40usize {
            let h = harness(8, 1, 2, BatchState::Running);
            h.fp.crash_at(step, after);
            let mut r = runner(&h, 2, BatchState::Running);
            let _ = block_on(r.drive());
            h.core.pause_job(1, PauseReason::Offline);
            let _ = block_on(r.drive());
            let _ = block_on(r.drive());
            drop(r);
            h.fp.revive();
            // The restarted core has no paused job any more.
            h.core.resume_job(1);
            let mut r = recover(&h, 2).unwrap();
            let jobs = h.core.jobs();
            for _ in 0..4 {
                block_on(r.drive()).unwrap();
            }
            assert_eq!(r.state(), BatchState::Paused, "step {step} after {after}");
            assert_eq!(r.pause_reason(), Some(&BatchPauseReason::Restart));
            assert_eq!(h.store.state(), BatchState::Paused);
            assert_eq!(h.core.jobs(), jobs, "nothing submitted without a resume");
            block_on(r.resume()).unwrap();
            assert_eq!(run(&mut r, &h.core, 3).unwrap(), BatchState::Completed);
            for c in &h.chunks {
                assert_eq!(h.core.submit_calls(c.chunk_no), 1);
            }
        }
    }
}

#[test]
fn a_submit_that_worked_but_lost_its_reply_is_adopted_not_failed() {
    let h = harness(4, 1, 2, BatchState::Running);
    let mut r = runner(&h, 2, BatchState::Running);
    h.core.lose_next_submit_replies(2);
    block_on(r.drive()).unwrap();
    assert_eq!(r.state(), BatchState::Running);
    assert_eq!(h.core.jobs(), 2);
    assert!(h.store.job(1).is_some() && h.store.job(2).is_some());
    assert_eq!(run(&mut r, &h.core, 4).unwrap(), BatchState::Completed);
    for c in &h.chunks {
        assert_eq!(h.core.submit_calls(c.chunk_no), 1);
    }
}

#[test]
fn an_ambiguous_refusal_is_unknown_not_failed() {
    let h = harness(4, 1, 2, BatchState::Running);
    let mut r = runner(&h, 1, BatchState::Running);
    h.core.reject_next_submits(1, ErrorCode::ETransportTimeout);
    assert!(block_on(r.drive()).is_err());
    assert_eq!(r.state(), BatchState::Paused);
    assert_eq!(h.store.rows()[&1], RowState::Queued, "not Failed");
    block_on(r.resume()).unwrap();
    assert_eq!(run(&mut r, &h.core, 4).unwrap(), BatchState::Completed);
}

// ---- lanes: the window per printer, the media hold (LP-404, LP-815) -------------------------

fn lane_runner(h: &H, lanes: &[(u32, Lane)]) -> R {
    let map = lanes.iter().copied().collect();
    let _ = h.store.clone().pack_journal();
    runner(h, 2, BatchState::Running).with_lanes(&map)
}

#[test]
fn window_is_per_printer_and_capped_per_run() {
    // Ten chunks of one row: five on lane 0, five on lane 1, alternating.
    let h = harness(10, 1, 1, BatchState::Running);
    let lanes: Vec<(u32, Lane)> = (1..=10).map(|n| (n, Lane::new(n % 2, 0))).collect();
    let mut r = lane_runner(&h, &lanes);
    let o = block_on(r.drive()).unwrap();
    // Two per lane: four in flight, not two.
    assert_eq!((o.submitted, o.in_flight), (4, 4));
    // Lane 0 holds chunks 2 and 4 (n % 2 == 0), lane 1 chunks 1 and 3: in chunk order.
    for n in [1, 2, 3, 4] {
        assert_eq!(h.core.submit_calls(n), 1, "chunk {n}");
    }
    assert_eq!(h.core.submit_calls(5), 0);
    let mut max = 0;
    for _ in 0..1_000 {
        h.core.advance(1);
        let o = block_on(r.drive()).unwrap();
        max = max.max(o.in_flight);
        if r.state().is_finished() {
            break;
        }
    }
    assert_eq!(max, 4);
    assert_eq!(r.state(), BatchState::Completed);
}

#[test]
fn one_slow_printer_does_not_hold_back_the_other() {
    let h = harness(6, 1, 1, BatchState::Running);
    // Chunks 1..=3 on lane 0, chunks 4..=6 on lane 1.
    let lanes: Vec<(u32, Lane)> = (1..=6)
        .map(|n| (n, Lane::new(u32::from(n > 3), 0)))
        .collect();
    let mut r = lane_runner(&h, &lanes);
    block_on(r.drive()).unwrap();
    // Lane 0 is stuck (nothing advances it); lane 1 still got its two.
    assert_eq!(h.core.submit_calls(4), 1);
    assert_eq!(h.core.submit_calls(5), 1);
    assert_eq!(h.core.submit_calls(3), 0);
    assert_eq!(h.core.submit_calls(6), 0);
}

#[test]
fn media_change_holds_only_its_printer_until_confirmed() {
    // Lane 0: chunk 1 media 0, chunk 2 media 1. Lane 1: chunk 3 media 0.
    let h = harness(3, 1, 1, BatchState::Running);
    let lanes = [
        (1, Lane::new(0, 0)),
        (2, Lane::new(0, 1)),
        (3, Lane::new(1, 0)),
    ];
    let mut r = lane_runner(&h, &lanes);
    block_on(r.drive()).unwrap();
    // Chunk 2 waits for chunk 1 to drain; chunk 3 goes at once.
    assert_eq!(h.core.submit_calls(2), 0);
    assert_eq!(h.core.submit_calls(3), 1);
    assert!(r.lane_holds().is_empty(), "the lane is still printing");
    h.core.run_all();
    block_on(r.drive()).unwrap();
    block_on(r.drive()).unwrap();
    assert_eq!(r.lane_holds(), vec![Lane::new(0, 1)]);
    assert_eq!(
        h.core.submit_calls(2),
        0,
        "nothing is sent before the person confirms"
    );
    assert_eq!(r.state(), BatchState::Running);
    block_on(r.resume_lane(0)).unwrap();
    assert!(r.lane_holds().is_empty());
    let end = run(&mut r, &h.core, 1).unwrap();
    assert_eq!(end, BatchState::Completed);
    assert_eq!(h.core.submit_calls(2), 1);
}

// ---- the pack journal: crash at every step with two lanes and out-of-order numbers --------

fn lane_of(chunk_no: u32) -> Lane {
    Lane::new(chunk_no % 2, 0)
}

fn lane_recover(h: &H) -> Result<R, BatchError> {
    let mut rb = h.store.recovered(&h.chunks);
    for c in &mut rb.chunks {
        c.lane = lane_of(c.chunk.chunk_no);
    }
    block_on(Runner::recover(
        h.store.clone(),
        h.core.clone(),
        setup(h, 2),
        rb,
    ))
}

fn lane_crash_scenario(crash: Option<(usize, bool)>) -> usize {
    let h = harness(6, 1, 1, BatchState::Running);
    let _ = h.store.clone().pack_journal();
    if let Some((step, after)) = crash {
        h.fp.crash_at(step, after);
    }
    let lanes: std::collections::BTreeMap<u32, Lane> = h
        .chunks
        .iter()
        .map(|c| (c.chunk_no, lane_of(c.chunk_no)))
        .collect();
    let mut r = runner(&h, 2, BatchState::Running).with_lanes(&lanes);
    let first = run(&mut r, &h.core, 2);
    let steps = h.fp.steps();
    let mut r = if first.is_err() || h.fp.crashed() {
        drop(r);
        h.fp.revive();
        let mut r2 = lane_recover(&h).unwrap();
        if !r2.state().is_finished() {
            assert_eq!(r2.state(), BatchState::Paused, "{crash:?}");
            block_on(r2.resume()).unwrap();
        }
        r2
    } else {
        r
    };
    assert_eq!(
        run(&mut r, &h.core, 2).unwrap(),
        BatchState::Completed,
        "{crash:?}"
    );
    // Each chunk went to core once (a crash after the submit and before the attach is found
    // again by its origin, never sent twice), and every label printed once.
    for c in &h.chunks {
        assert_eq!(
            h.core.submit_calls(c.chunk_no),
            1,
            "{crash:?} chunk {}",
            c.chunk_no
        );
    }
    assert_eq!(h.core.jobs(), h.chunks.len());
    let mut seen = BTreeSet::new();
    for l in h.core.printed() {
        assert!(
            seen.insert((l.row_no, l.copy)),
            "{crash:?} printed twice {l:?}"
        );
    }
    assert_eq!(seen.len(), 6, "{crash:?}");
    steps
}

#[test]
fn lanes_submit_once_after_crash_at_every_step() {
    let total = lane_crash_scenario(None);
    assert!(total > 10);
    for step in 1..=total + 2 {
        for after in [false, true] {
            lane_crash_scenario(Some((step, after)));
        }
    }
}
