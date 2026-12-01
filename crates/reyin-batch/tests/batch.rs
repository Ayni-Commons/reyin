//! Tests of the batch skeleton: range, copies, chunk planner and limits.
#![allow(clippy::unwrap_used)]

use reyin_batch::limits::*;
use reyin_batch::{BatchError, BatchSpec, PlannedRow, RowRange, TemplateRef, plan_chunks};
use reyin_data::{
    ColumnBinding, ColumnMapping, ColumnRef, Format, Limits, MappedRecords, SourceInfo,
    TableBuilder, ValidateOptions, map,
};
use reyin_model::ids::PrinterId;
use reyin_model::label::{VariableDecl, VariableKind};

/// Rows of one `n` column: a number is a valid row, anything else an invalid one.
fn records(cells: &[&str]) -> MappedRecords {
    let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
    b.headers(["n"]).unwrap();
    for (i, c) in cells.iter().enumerate() {
        b.push_text_row(i as u64 + 2, [*c]).unwrap();
    }
    let decl = VariableDecl {
        key: "n".into(),
        kind: VariableKind::Number { pattern: None },
        label: "n".into(),
        required: true,
        default: None,
    };
    let mapping = ColumnMapping::new(vec![ColumnBinding::new(
        "n",
        ColumnRef::ByHeader("n".into()),
    )]);
    let mut o = ValidateOptions::default();
    o.untrusted = false;
    map(&b.finish(), &mapping, &[decl], &o).unwrap()
}

fn spec(cells: &[&str]) -> BatchSpec {
    BatchSpec::new(
        TemplateRef::Id("builtin:x".into()),
        records(cells),
        PrinterId("p".into()),
    )
}

fn invalid_field(r: Result<impl std::fmt::Debug, BatchError>) -> &'static str {
    match r {
        Err(BatchError::InvalidSpec { field }) => field,
        other => panic!("expected InvalidSpec, got {other:?}"),
    }
}

mod chunking {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        /// no job above 1000 labels or 4 MiB; order kept.
        #[test]
        fn property_limits(
            sizes in proptest::collection::vec(0usize..=MAX_CHUNK_RECORD_BYTES, 0..16),
            gaps in proptest::collection::vec(1u32..4, 16),
            copies in 1u32..=1000,
            chunk_size in 1u32..=1000,
        ) {
            let mut no = 0;
            let rows: Vec<PlannedRow> = sizes.iter().zip(&gaps).map(|(s, g)| {
                no += g;
                PlannedRow::new(no, *s)
            }).collect();
            let chunks = plan_chunks(&rows, copies, chunk_size).unwrap();
            let per = chunk_size.min(MAX_LABELS_PER_CHUNK / copies) as usize;
            let mut flat = Vec::new();
            for (i, c) in chunks.iter().enumerate() {
                prop_assert_eq!(c.chunk_no, i as u32 + 1);
                prop_assert!(!c.rows.is_empty() && c.rows.len() <= per);
                prop_assert!(c.labels <= MAX_LABELS_PER_CHUNK);
                prop_assert_eq!(c.labels, c.rows.len() as u32 * copies);
                prop_assert!(c.record_bytes <= MAX_CHUNK_RECORD_BYTES);
                flat.extend_from_slice(&c.rows);
            }
            let want: Vec<u32> = rows.iter().map(|r| r.row_no).collect();
            prop_assert_eq!(flat, want);
        }
    }

    #[test]
    fn rows_per_chunk_formula() {
        for (chunk_size, copies, want) in
            [(500, 1, 500), (500, 3, 333), (1000, 1000, 1), (10, 1000, 1)]
        {
            let rows: Vec<PlannedRow> = (1..=1000).map(|n| PlannedRow::new(n, 1)).collect();
            let chunks = plan_chunks(&rows, copies, chunk_size).unwrap();
            assert_eq!(chunks[0].rows.len(), want, "{chunk_size} x {copies}");
        }
    }

    /// input order across chunks and invalid gaps.
    #[test]
    fn order_with_gaps() {
        // Rows 3, 5 and 8 are invalid.
        let s = spec(&["1", "2", "x", "4", "x", "6", "7", "x", "9"]);
        let sel = s.select().unwrap();
        assert_eq!((sel.selected, sel.invalid), (9, 3));
        let mut s = s;
        s.chunk_size = 2;
        let chunks = s.chunks().unwrap();
        let rows: Vec<Vec<u32>> = chunks.iter().map(|c| c.rows.clone()).collect();
        assert_eq!(rows, [vec![1, 2], vec![4, 6], vec![7, 9]]);
        assert_eq!(
            chunks.iter().map(|c| c.chunk_no).collect::<Vec<_>>(),
            [1, 2, 3]
        );
    }

    #[test]
    fn copies_count_physical_labels() {
        let mut s = spec(&["1", "2", "3", "4", "5", "6", "7"]);
        s.copies = 400; // floor(1000 / 400) = 2 rows per chunk
        s.options.copies = Some(400);
        let chunks = s.chunks().unwrap();
        assert_eq!(
            chunks.iter().map(|c| c.labels).collect::<Vec<_>>(),
            [800, 800, 800, 400]
        );
    }
}

mod spec {
    use super::*;

    /// Range, copies and limit errors name the field.
    #[test]
    fn range_copies_limits() {
        let s = spec(&["1", "2", "3", "4", "5"]);
        // Range drops rows before validation and does not count them as skipped.
        let mut r = s.clone();
        r.range = Some(RowRange::new(2, Some(4)));
        let sel = r.select().unwrap();
        assert_eq!(
            sel.ready.iter().map(|x| x.row_no).collect::<Vec<_>>(),
            [2, 3, 4]
        );
        assert_eq!((sel.selected, sel.invalid), (3, 0));
        r.range = Some(RowRange::new(4, None));
        assert_eq!(r.select().unwrap().ready.len(), 2);
        r.range = Some(RowRange::new(5, Some(5)));
        assert_eq!(r.select().unwrap().ready[0].row_no, 5);
        // Range errors name the field.
        for (range, field) in [
            (RowRange::new(0, None), "range.first"),
            (RowRange::new(0, Some(3)), "range.first"),
            (RowRange::new(4, Some(3)), "range.last"),
            (RowRange::new(1, Some(6)), "range.last"),
            (RowRange::new(6, None), "range.first"),
        ] {
            let mut r = s.clone();
            r.range = Some(range);
            assert_eq!(invalid_field(r.select()), field, "{range:?}");
        }
        // Copies and chunk size.
        for (copies, ok) in [(0, false), (1, true), (1000, true), (1001, false)] {
            let mut c = s.clone();
            c.copies = copies;
            assert_eq!(c.select().is_ok(), ok, "copies {copies}");
            if !ok {
                assert_eq!(invalid_field(c.select()), "copies");
            }
        }
        let mut c = s.clone();
        c.chunk_size = 0;
        assert_eq!(invalid_field(c.select()), "chunk_size");
        c.chunk_size = 1001;
        assert_eq!(invalid_field(c.select()), "chunk_size");
        let mut c = s.clone();
        c.copies = 2;
        c.options.copies = Some(3);
        assert_eq!(invalid_field(c.select()), "options.copies");
        c.options.copies = Some(2);
        c.select().unwrap();
        // 5 rows x 1000 copies = 5000 labels is fine; the batch label cap is a count.
        let mut c = s.clone();
        c.copies = 1000;
        c.select().unwrap();
    }

    #[test]
    fn empty_selection_is_refused() {
        let s = spec(&[]);
        assert_eq!(invalid_field(s.select()), "rows");
        // Only invalid rows are still rows of the batch.
        assert_eq!(spec(&["x", "y"]).select().unwrap().ready.len(), 0);
    }
}

mod limits {
    use super::*;
    use reyin_batch::check_counts;

    /// Limits and their errors; checked on counts, no allocation.
    #[test]
    fn all() {
        assert_eq!(
            (MAX_ROWS, MAX_LABELS, MAX_LABELS_PER_CHUNK),
            (100_000, 1_000_000, 1000)
        );
        assert_eq!(
            (MAX_CHUNK_RECORD_BYTES, MAX_RECORD_BYTES),
            (4 << 20, 64 << 20)
        );
        check_counts(100_000, 10).unwrap();
        check_counts(1000, 1000).unwrap();
        assert!(matches!(
            check_counts(100_001, 1),
            Err(BatchError::TooLarge {
                what: "rows",
                limit: 100_000
            })
        ));
        assert!(matches!(
            check_counts(1001, 1000),
            Err(BatchError::TooLarge {
                what: "physical_labels",
                limit: 1_000_000
            })
        ));
        assert!(matches!(
            check_counts(u64::MAX, 1000),
            Err(BatchError::TooLarge { what: "rows", .. })
        ));
        // Planner: labels (rows x copies), then record bytes, before any chunk exists.
        let rows: Vec<PlannedRow> = (1..=50_001).map(|n| PlannedRow::new(n, 0)).collect();
        assert!(matches!(
            plan_chunks(&rows, 20, 500),
            Err(BatchError::TooLarge {
                what: "physical_labels",
                ..
            })
        ));
        let rows: Vec<PlannedRow> = (1..=17).map(|n| PlannedRow::new(n, 4 << 20)).collect();
        assert!(matches!(
            plan_chunks(&rows, 1, 500),
            Err(BatchError::TooLarge { what: "records", limit }) if limit == 64 << 20
        ));
        let rows = [PlannedRow::new(1, (4 << 20) + 1)];
        assert!(matches!(
            plan_chunks(&rows, 1, 500),
            Err(BatchError::TooLarge { what: "record", .. })
        ));
        let rows: Vec<PlannedRow> = (1..=100_001).map(|n| PlannedRow::new(n, 0)).collect();
        assert!(matches!(
            plan_chunks(&rows, 1, 500),
            Err(BatchError::TooLarge { what: "rows", .. })
        ));
        // Codes of the registry.
        let e = BatchError::TooLarge {
            what: "physical_labels",
            limit: 1,
        };
        assert_eq!(e.code(), reyin_model::ErrorCode::EDocumentTooLarge);
    }
}

mod copies {
    use super::*;
    use reyin_batch::PlannedRow;
    use reyin_model::label::Element;
    use reyin_templates::{CounterSource, Engine, RenderContext};

    /// each copy takes the next counter value, record-major,
    /// copies of one record adjacent; the same loop core runs per chunk. Row `k` of a
    /// chunk owns labels `[k * copies, (k + 1) * copies)`.
    #[test]
    fn counter_values_per_copy() {
        let mut doc = reyin_templates::builtin::get("builtin:asset-tag").unwrap();
        for el in &mut doc.elements {
            if let Element::Counter(c) = el {
                c.step = 3;
            }
        }
        let record = reyin_templates::builtin::sample("builtin:asset-tag").unwrap();
        let (rows, copies) = (3u32, 2u32);
        let planned: Vec<PlannedRow> = (1..=rows).map(|n| PlannedRow::new(n, 1)).collect();
        let chunks = plan_chunks(&planned, copies, 500).unwrap();
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0].labels, rows * copies);

        let engine = Engine::new();
        let mut ctx = RenderContext::fixed();
        let mut counters = std::collections::BTreeMap::new();
        let mut texts = Vec::new();
        for _row in &chunks[0].rows {
            for _ in 0..copies {
                ctx.counters = CounterSource::Local(counters.clone());
                let out = engine
                    .resolve(&doc, std::slice::from_ref(&record), &mut ctx)
                    .unwrap();
                counters.extend(out.counters_next);
                for l in out.labels {
                    for el in l.document.elements {
                        if let Element::Text(t) = el
                            && t.common.id == "seq-no"
                        {
                            texts.push(t.text);
                        }
                    }
                }
            }
        }
        assert_eq!(
            texts,
            [
                "SEQ-000001",
                "SEQ-000004",
                "SEQ-000007",
                "SEQ-000010",
                "SEQ-000013",
                "SEQ-000016"
            ]
        );
        // Row k owns its copies' adjacent values.
        let k = 1usize;
        let own = &texts[k * copies as usize..(k + 1) * copies as usize];
        assert_eq!(own, ["SEQ-000007", "SEQ-000010"]);
    }
}

mod state {
    use super::*;
    use reyin_batch::{BatchOp, BatchState, StartMode};

    /// Every (state, operation) pair against the written table; anything not listed is
    /// refused with `InvalidState` naming the operation and the state.
    #[test]
    fn transitions_exhaustive() {
        use BatchOp as O;
        use BatchState as S;
        let ops = [
            O::Release,
            O::Pause,
            O::Resume,
            O::Cancel,
            O::CancelFinished,
            O::Complete,
            O::CompleteWithFailures,
            O::Retry,
            O::Fail,
        ];
        let table: &[(S, O, S)] = &[
            (S::Pending, O::Release, S::Running),
            (S::Pending, O::Cancel, S::Canceled),
            (S::Pending, O::Fail, S::Failed),
            (S::Running, O::Pause, S::Paused),
            (S::Running, O::Cancel, S::Canceling),
            (S::Running, O::Complete, S::Completed),
            (
                S::Running,
                O::CompleteWithFailures,
                S::CompletedWithFailures,
            ),
            (S::Running, O::Fail, S::Failed),
            (S::Paused, O::Pause, S::Paused),
            (S::Paused, O::Resume, S::Running),
            (S::Paused, O::Cancel, S::Canceling),
            (S::Paused, O::Fail, S::Failed),
            (S::Canceling, O::Cancel, S::Canceling),
            (S::Canceling, O::CancelFinished, S::Canceled),
            (S::Canceling, O::Fail, S::Failed),
            (S::Canceled, O::Cancel, S::Canceled),
            (S::CompletedWithFailures, O::Retry, S::Running),
        ];
        let mut accepted = 0;
        for from in S::ALL {
            for op in ops {
                let got = from.apply(op);
                match table.iter().find(|(f, o, _)| *f == from && *o == op) {
                    Some((_, _, to)) => {
                        let t = got.unwrap();
                        assert_eq!((t.from, t.to), (from, *to), "{from:?} {op:?}");
                        assert_eq!(t.changed(), from != *to);
                        accepted += 1;
                    }
                    None => match got {
                        Err(BatchError::InvalidState { op: o, state }) => {
                            assert_eq!((o, state), (op.name(), from));
                        }
                        other => panic!("{from:?} {op:?} should be refused, got {other:?}"),
                    },
                }
            }
        }
        assert_eq!(accepted, table.len());
    }

    #[test]
    fn terminal_states_refuse_every_control_op() {
        for from in [S::Completed, S::Failed] {
            for op in [
                BatchOp::Pause,
                BatchOp::Cancel,
                BatchOp::Retry,
                BatchOp::Fail,
            ] {
                assert!(from.apply(op).is_err(), "{from:?} {op:?}");
            }
        }
        // `CompletedWithFailures` cannot be paused, canceled or failed either.
        for op in [
            BatchOp::Pause,
            BatchOp::Cancel,
            BatchOp::Fail,
            BatchOp::Release,
        ] {
            assert!(BatchState::CompletedWithFailures.apply(op).is_err());
        }
    }

    use BatchState as S;

    #[test]
    fn pause_and_cancel_are_idempotent() {
        assert!(!S::Paused.apply(BatchOp::Pause).unwrap().changed());
        assert!(!S::Canceling.apply(BatchOp::Cancel).unwrap().changed());
        assert!(!S::Canceled.apply(BatchOp::Cancel).unwrap().changed());
        assert!(S::Running.apply(BatchOp::Resume).is_err());
        assert!(S::Running.apply(BatchOp::Release).is_err());
    }

    #[test]
    fn pending_until_release() {
        let s = S::initial(StartMode::Pending);
        assert_eq!(s, S::Pending);
        // Nothing but release, cancel and fail moves it.
        for op in [
            BatchOp::Pause,
            BatchOp::Resume,
            BatchOp::Complete,
            BatchOp::Retry,
        ] {
            assert!(s.apply(op).is_err(), "{op:?}");
        }
        assert_eq!(s.apply(BatchOp::Release).unwrap().to, S::Running);
        assert_eq!(s.apply(BatchOp::Cancel).unwrap().to, S::Canceled);
        assert!(!s.is_terminal());
    }

    #[test]
    fn invalid_state_error_code() {
        let e = S::Completed.apply(BatchOp::Pause).unwrap_err();
        assert_eq!(e.code(), reyin_model::ErrorCode::EBatchState);
        assert_eq!(
            e.to_string(),
            "operation pause is not allowed in state completed"
        );
    }
}

mod reconcile {

    use reyin_batch::{
        BatchOp, BatchState, CancelOrigin, JobSnapshot, RowCounts, RowState as R, SkipReason,
        reconcile_chunk,
    };
    use reyin_model::ErrorCode;
    use reyin_model::event::{JobState as J, PauseReason};

    const CODE: ErrorCode = ErrorCode::ETransportBusy;

    fn queued(n: usize) -> Vec<R> {
        vec![R::Queued; n]
    }

    fn run(copies: u32, rows: &[R], job: &JobSnapshot, c: CancelOrigin) -> Vec<R> {
        let out = reconcile_chunk(copies, rows, job, c).unwrap();
        assert_eq!(out.len(), rows.len());
        // Idempotent: a second pass over the result changes nothing.
        assert_eq!(reconcile_chunk(copies, &out, job, c).unwrap(), out);
        out
    }

    /// Row states follow `labels_confirmed`: 7 confirmed labels at 3 copies means two
    /// printed rows and the third in flight.
    #[test]
    fn uses_confirmed() {
        let job = JobSnapshot::new(J::Processing, 7);
        let out = run(3, &queued(5), &job, CancelOrigin::Batch);
        assert_eq!(
            out,
            [R::Printed, R::Printed, R::Printing, R::Queued, R::Queued]
        );
        // Exactly on a boundary: the next row is the one in flight.
        let job = JobSnapshot::new(J::Processing, 6);
        let out = run(3, &queued(3), &job, CancelOrigin::Batch);
        assert_eq!(out, [R::Printed, R::Printed, R::Printing]);
        // Nothing confirmed yet while pending: nothing is in flight.
        let job = JobSnapshot::new(J::Pending, 0);
        assert_eq!(run(2, &queued(2), &job, CancelOrigin::Batch), queued(2));
        // Counts beyond the chunk do not panic or invent rows.
        let job = JobSnapshot::new(J::Processing, u32::MAX);
        assert_eq!(
            run(1, &queued(2), &job, CancelOrigin::Batch),
            [R::Printed; 2]
        );
    }

    #[test]
    fn progress_only_moves_forward() {
        let rows = queued(4);
        let mut prev = 0;
        for n in 0..=4 {
            let out = run(
                1,
                &rows,
                &JobSnapshot::new(J::Processing, n),
                CancelOrigin::Batch,
            );
            let printed = out.iter().filter(|r| **r == R::Printed).count();
            assert_eq!(printed, n as usize);
            assert!(printed >= prev);
            prev = printed;
        }
    }

    #[test]
    fn completed_prints_every_remaining_row() {
        let job = JobSnapshot::new(J::Completed, 0);
        let rows = [R::Queued, R::Printing, R::Pending];
        assert_eq!(run(2, &rows, &job, CancelOrigin::Batch), [R::Printed; 3]);
    }

    #[test]
    fn failed_job_interrupts_the_row_in_flight_only() {
        let mut job = JobSnapshot::new(J::Failed, 4);
        job.error = Some(CODE);
        let out = run(2, &queued(5), &job, CancelOrigin::Batch);
        assert_eq!(
            out,
            [
                R::Printed,
                R::Printed,
                R::Interrupted,
                R::Failed(CODE),
                R::Failed(CODE)
            ]
        );
        // No error code on the job: a fixed internal code, never a missing one.
        let job = JobSnapshot::new(J::Failed, 0);
        let out = run(1, &queued(2), &job, CancelOrigin::Batch);
        assert_eq!(out, [R::Interrupted, R::Failed(ErrorCode::EInternal)]);
    }

    #[test]
    fn cancel_by_batch_skips_unsent_and_keeps_printed() {
        let job = JobSnapshot::new(J::Canceled, 2);
        let rows = [R::Printing, R::Printing, R::Printing, R::Queued, R::Pending];
        let out = run(1, &rows, &job, CancelOrigin::Batch);
        assert_eq!(
            out,
            [
                R::Printed,
                R::Printed,
                R::Interrupted,
                R::Skipped(SkipReason::Canceled),
                R::Skipped(SkipReason::Canceled)
            ]
        );
        // A row last seen Queued at the in-flight position is doubtful, never skipped.
        let job = JobSnapshot::new(J::Canceled, 1);
        let out = run(1, &queued(3), &job, CancelOrigin::Batch);
        assert_eq!(
            out,
            [R::Printed, R::Interrupted, R::Skipped(SkipReason::Canceled)]
        );
        // Pending rows were never in a job: still skipped.
        let job = JobSnapshot::new(J::Canceled, 0);
        let out = run(1, &[R::Pending, R::Pending], &job, CancelOrigin::Batch);
        assert_eq!(out, [R::Skipped(SkipReason::Canceled); 2]);
    }

    #[test]
    fn cancel_by_other_fails_with_the_job_code_or_interrupts() {
        let mut job = JobSnapshot::new(J::Canceled, 1);
        job.error = Some(CODE);
        let out = run(1, &queued(3), &job, CancelOrigin::Other);
        assert_eq!(out, [R::Printed, R::Interrupted, R::Failed(CODE)]);
        let job = JobSnapshot::new(J::Canceled, 1);
        let out = run(1, &queued(3), &job, CancelOrigin::Other);
        assert_eq!(out, [R::Printed, R::Interrupted, R::Interrupted]);
    }

    #[test]
    fn printer_pause_keeps_rows_and_resume_restarts_progress() {
        let mut job = JobSnapshot::new(J::Paused, 1);
        job.pause_reason = Some(PauseReason::Offline);
        let rows = [R::Printing, R::Printing, R::Queued];
        let out = run(1, &rows, &job, CancelOrigin::Batch);
        assert_eq!(out, [R::Printed, R::Printing, R::Queued]);
        // The job resumes: the first open row is printing again.
        let job = JobSnapshot::new(J::Processing, 1);
        assert_eq!(
            run(1, &out, &job, CancelOrigin::Batch),
            [R::Printed, R::Printing, R::Queued]
        );
    }

    /// Doubtful labels are 1-based and cover whole rows they touch.
    #[test]
    fn needs_user_interrupts_the_doubtful_rows() {
        let mut job = JobSnapshot::new(J::Paused, 3);
        job.pause_reason = Some(PauseReason::NeedsUser {
            doubtful_from: 4,
            doubtful_to: 5,
        });
        // 2 copies: labels 1-2 row0, 3-4 row1, 5-6 row2, 7-8 row3.
        let out = run(2, &queued(4), &job, CancelOrigin::Batch);
        assert_eq!(out, [R::Printed, R::Interrupted, R::Interrupted, R::Queued]);
    }

    #[test]
    fn restart_reasons_are_conservative() {
        let mut job = JobSnapshot::new(J::Paused, 1);
        job.pause_reason = Some(PauseReason::HostRestarted);
        let out = run(1, &queued(3), &job, CancelOrigin::Batch);
        assert_eq!(out, [R::Printed, R::Interrupted, R::Queued]);
        job.pause_reason = Some(PauseReason::SecretsNotRetained);
        let out = run(1, &queued(3), &job, CancelOrigin::Batch);
        assert_eq!(out, [R::Printed, R::Interrupted, R::Interrupted]);
    }

    /// A choice already made on a doubtful row is never overwritten, and final rows stay.
    #[test]
    fn resolved_rows_are_left_alone() {
        let rows = [
            R::Interrupted,
            R::Failed(CODE),
            R::Skipped(SkipReason::Canceled),
            R::Printed,
            R::Queued,
        ];
        for state in [
            J::Failed,
            J::Canceled,
            J::Completed,
            J::Processing,
            J::Paused,
        ] {
            let job = JobSnapshot::new(state, 0);
            let out = run(1, &rows, &job, CancelOrigin::Batch);
            assert_eq!(out[..4], rows[..4], "{state:?}");
        }
    }

    #[test]
    fn a_printed_row_never_moves_back() {
        for state in [
            J::Pending,
            J::Held,
            J::Processing,
            J::Failed,
            J::Canceled,
            J::Paused,
        ] {
            let job = JobSnapshot::new(state, 0);
            assert_eq!(
                run(1, &[R::Printed], &job, CancelOrigin::Batch),
                [R::Printed]
            );
        }
    }

    #[test]
    fn pending_rows_with_a_job_are_queued_first() {
        let job = JobSnapshot::new(J::Pending, 0);
        let out = run(1, &[R::Pending, R::Pending], &job, CancelOrigin::Batch);
        assert_eq!(out, [R::Queued, R::Queued]);
    }

    #[test]
    fn zero_copies_is_refused() {
        let job = JobSnapshot::new(J::Processing, 0);
        assert!(reconcile_chunk(0, &queued(1), &job, CancelOrigin::Batch).is_err());
    }

    /// After a restart the same reconcile gives the same rows, whatever happened
    /// between two passes, and the batch settles from the counts.
    #[test]
    fn reconcile_after_restart_is_idempotent() {
        let mut job = JobSnapshot::new(J::Paused, 2);
        job.pause_reason = Some(PauseReason::HostRestarted);
        let before = [R::Printing, R::Printing, R::Printing, R::Queued];
        let first = run(1, &before, &job, CancelOrigin::Batch);
        assert_eq!(first, [R::Printed, R::Printed, R::Interrupted, R::Queued]);
        // A crash before the write: the old rows reconcile to the same answer.
        assert_eq!(run(1, &before, &job, CancelOrigin::Batch), first);
        // The stored batch state comes back paused, also when repeated.
        let s = BatchState::Running.after_restart(false);
        assert_eq!(s, BatchState::Paused);
        assert_eq!(s.after_restart(false), s);
        // Nothing settles while a row waits.
        assert_eq!(s.settle(&RowCounts::from_states(&first)), None);
        let running = BatchState::Running;
        assert_eq!(running.settle(&RowCounts::from_states(&first)), None);
    }

    #[test]
    fn finished_chunk_settles_the_batch() {
        let job = JobSnapshot::new(J::Completed, 2);
        let rows = run(1, &queued(2), &job, CancelOrigin::Batch);
        let counts = RowCounts::from_states(&rows);
        assert_eq!(BatchState::Running.settle(&counts), Some(BatchOp::Complete));
        let mut job = JobSnapshot::new(J::Failed, 1);
        job.error = Some(CODE);
        let rows = run(1, &queued(2), &job, CancelOrigin::Batch);
        assert_eq!(
            BatchState::Running.settle(&RowCounts::from_states(&rows)),
            Some(BatchOp::CompleteWithFailures)
        );
    }

    mod property {
        use super::*;
        use proptest::prelude::*;

        proptest! {
            /// For any inputs: same length, no panic, idempotent, printed rows stay
            /// printed, and no row moves by a pair the row table refuses.
            #[test]
            fn legal_and_idempotent(
                copies in 1u32..5,
                confirmed in 0u32..30,
                n in 0usize..12,
                job_state in 0usize..8,
                pause in 0usize..6,
                other in any::<bool>(),
                has_error in any::<bool>(),
                seed in proptest::collection::vec(0usize..4, 12),
            ) {
                let states = [J::Pending, J::Processing, J::Paused, J::Reconnecting,
                              J::Held, J::Completed, J::Canceled, J::Failed];
                let mut job = JobSnapshot::new(states[job_state], confirmed);
                job.error = if has_error { Some(CODE) } else { None };
                job.pause_reason = match pause {
                    0 => None,
                    1 => Some(PauseReason::Offline),
                    2 => Some(PauseReason::HostRestarted),
                    3 => Some(PauseReason::SecretsNotRetained),
                    4 => Some(PauseReason::NeedsUser { doubtful_from: 2, doubtful_to: 7 }),
                    _ => Some(PauseReason::Expired),
                };
                let rows: Vec<R> = (0..n).map(|i| match seed[i] {
                    0 => R::Pending, 1 => R::Queued, 2 => R::Printing, _ => R::Printed,
                }).collect();
                let origin = if other { CancelOrigin::Other } else { CancelOrigin::Batch };
                let out = reconcile_chunk(copies, &rows, &job, origin).unwrap();
                prop_assert_eq!(out.len(), rows.len());
                let c = RowCounts::from_states(&out);
                prop_assert_eq!(
                    c.pending + c.queued + c.printing + c.printed + c.failed + c.skipped + c.interrupted,
                    out.len() as u32
                );
                prop_assert_eq!(&reconcile_chunk(copies, &out, &job, origin).unwrap(), &out);
                for (a, b) in rows.iter().zip(&out) {
                    if *a == R::Printed { prop_assert_eq!(b, &R::Printed); }
                    prop_assert!(a == b || a.can_move_to(*b)
                        || (*a == R::Pending && R::Queued.can_move_to(*b)),
                        "{:?} -> {:?}", a, b);
                }
            }
        }
    }
}
