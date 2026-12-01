//! Pack runs over a real core `Manager` and the printer emulators (LP1 section 7): start,
//! two printers, idempotency, restart from the snapshot, retry. No hardware and no firmware.
#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

mod rig;

use reyin_batch::pack_run::PackRuns;
use reyin_batch::{
    BatchConfig, BatchError, BatchState, RetryOptions, RetryScope, RowState, StartMode,
    StartOptions,
};
use reyin_core::batch_log::BatchKind;
use rig::*;

mod pack {
    use super::*;

    fn runs(rig: &Rig) -> PackRuns {
        PackRuns::new(&rig.manager, BatchConfig::default()).unwrap()
    }

    fn immediate() -> StartOptions {
        StartOptions::default()
    }

    fn pending() -> StartOptions {
        let mut o = StartOptions::default();
        o.start_mode = StartMode::Pending;
        o
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pack_runs_to_completion_on_two_printers() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let plan = plan_list(&rig, 3, &rig.p1, &rig.p2, None).await;
        assert_eq!(plan.preview().prints, 9);
        let runs = runs(&rig);
        let run = runs.start_pack(plan, immediate()).await.unwrap();
        // Nothing is sent before the run is driven; the journal row is of kind pack.
        assert_eq!(rig.dev1.printed().len() + rig.dev2.printed().len(), 0);
        let info = rig
            .manager
            .batch_log()
            .info(run.id().as_str())
            .await
            .unwrap();
        assert_eq!(info.kind, BatchKind::Pack);
        assert!(!info.contains_secrets && info.resumable);
        assert_eq!(info.source_sha256, None);
        assert_eq!(run.shares().len(), 2);
        let end = run.drive_until_stable().await.unwrap();
        assert_eq!(end, BatchState::Completed);
        // Big labels (2 copies each) on printer one, small labels on printer two: LP-402.
        assert_eq!(rig.dev1.printed().len(), 6);
        assert_eq!(rig.dev2.printed().len(), 3);
        assert!(
            run.entries()
                .await
                .iter()
                .all(|(_, s)| *s == RowState::Printed)
        );
    }

    /// Runs a two-printer pack over a driver reporting `mode`; returns the end state and the
    /// number of labels that reached the devices.
    async fn run_with_count(mode: Miscount) -> (Result<BatchState, BatchError>, usize) {
        let dir = tempfile::tempdir().unwrap();
        let rig = open_with(
            dir.path(),
            std::sync::Arc::new(MiscountZpl::new(mode)),
            Vec::new(),
        )
        .await;
        let plan = plan_list(&rig, 3, &rig.p1, &rig.p2, None).await;
        let run = runs(&rig).start_pack(plan, immediate()).await.unwrap();
        let end = run.drive_until_stable().await;
        (end, rig.dev1.printed().len() + rig.dev2.printed().len())
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pack_chunk_with_a_different_driver_count_is_refused() {
        for mode in [Miscount::OneExtra, Miscount::OneFewer] {
            let (end, printed) = run_with_count(mode).await;
            assert_ne!(end.ok(), Some(BatchState::Completed), "{mode:?}");
            assert_eq!(printed, 0, "{mode:?}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pack_chunk_with_an_unknown_driver_count_is_refused() {
        let (end, printed) = run_with_count(Miscount::Unknown).await;
        assert_ne!(end.ok(), Some(BatchState::Completed));
        assert_eq!(printed, 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pack_chunk_with_a_matching_driver_count_prints() {
        let (end, printed) = run_with_count(Miscount::Exact).await;
        assert_eq!(end.unwrap(), BatchState::Completed);
        assert_eq!(printed, 9);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn same_key_same_plan_is_the_same_run_and_another_plan_conflicts() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let runs = runs(&rig);
        let a = runs
            .start_pack(
                plan_list(&rig, 2, &rig.p1, &rig.p2, Some("pack:one")).await,
                pending(),
            )
            .await
            .unwrap();
        let b = runs
            .start_pack(
                plan_list(&rig, 2, &rig.p1, &rig.p2, Some("pack:one")).await,
                pending(),
            )
            .await
            .unwrap();
        assert_eq!(a.id(), b.id());
        let other = plan_list(&rig, 3, &rig.p1, &rig.p2, Some("pack:one")).await;
        assert!(matches!(
            runs.start_pack(other, pending()).await,
            Err(BatchError::IdempotencyConflict)
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_unacknowledged_invalid_entry_and_a_zero_ready_plan_do_not_start() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let runs = runs(&rig);
        // A blank name makes both entries of its row invalid.
        let mut printers = std::collections::BTreeMap::new();
        printers.insert("a".to_owned(), rig.p1.clone());
        printers.insert("b".to_owned(), rig.p2.clone());
        let t = table(&["name"], &[vec!["x".into()], vec![String::new()]]);
        let spec = reyin_batch::pack::PackSpec::new(list_pack(), list_members(), printers, t);
        let plan = reyin_batch::pack::plan_pack(
            &reyin_batch::CorePlanHost::new(&rig.manager),
            &reyin_templates::Engine::new(),
            spec,
            &BatchConfig::default(),
            reyin_batch::PlanOrigin::unattended(),
            &reyin_data::Budget::default(),
        )
        .await
        .unwrap();
        assert!(plan.preview().invalid > 0);
        assert!(matches!(
            runs.start_pack(plan, immediate()).await,
            Err(BatchError::InvalidSpec {
                field: "accept_invalid"
            })
        ));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn restart_resumes_from_the_snapshot_and_prints_each_label_once() {
        let dir = tempfile::tempdir().unwrap();
        let id;
        {
            let rig = open(dir.path()).await;
            let runs = runs(&rig);
            let run = runs
                .start_pack(
                    plan_list(&rig, 3, &rig.p1, &rig.p2, None).await,
                    immediate(),
                )
                .await
                .unwrap();
            id = run.id().clone();
            rig.manager.clone().shutdown().await.ok();
        }
        let rig = open(dir.path()).await;
        let runs = runs(&rig);
        let rec = runs.recover().await.unwrap();
        assert!(rec.failed.is_empty() && rec.deferred.is_empty());
        let run = rec.loaded.into_iter().find(|r| r.id() == &id).unwrap();
        // A restart never prints by itself.
        assert_eq!(run.state().await, BatchState::Paused);
        run.drive().await.unwrap();
        assert_eq!(rig.dev1.printed().len() + rig.dev2.printed().len(), 0);
        run.resume().await.unwrap();
        assert_eq!(
            run.drive_until_stable().await.unwrap(),
            BatchState::Completed
        );
        assert_eq!(rig.dev1.printed().len(), 6);
        assert_eq!(rig.dev2.printed().len(), 3);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_pending_run_survives_a_restart_and_waits_for_release() {
        let dir = tempfile::tempdir().unwrap();
        let id;
        {
            let rig = open(dir.path()).await;
            let run = runs(&rig)
                .start_pack(plan_list(&rig, 1, &rig.p1, &rig.p2, None).await, pending())
                .await
                .unwrap();
            id = run.id().clone();
            rig.manager.clone().shutdown().await.ok();
        }
        let rig = open(dir.path()).await;
        let runs = runs(&rig);
        let run = runs
            .recover()
            .await
            .unwrap()
            .loaded
            .into_iter()
            .find(|r| r.id() == &id)
            .unwrap();
        assert_eq!(run.state().await, BatchState::Pending);
        run.release().await.unwrap();
        assert_eq!(
            run.drive_until_stable().await.unwrap(),
            BatchState::Completed
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_damaged_snapshot_fails_the_run_and_sends_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let id;
        {
            let rig = open(dir.path()).await;
            let run = runs(&rig)
                .start_pack(
                    plan_list(&rig, 1, &rig.p1, &rig.p2, None).await,
                    immediate(),
                )
                .await
                .unwrap();
            id = run.id().clone();
            rig.manager.clone().shutdown().await.ok();
        }
        let file = dir
            .path()
            .join("spool")
            .join(format!("batch-{id}"))
            .join("template.json");
        let mut bytes = std::fs::read(&file).unwrap();
        bytes[10] ^= 1;
        std::fs::write(&file, bytes).unwrap();
        let rig = open(dir.path()).await;
        let rec = runs(&rig).recover().await.unwrap();
        assert_eq!(rec.failed, [id.to_string()]);
        assert!(rec.loaded.is_empty());
        assert_eq!(rig.dev1.printed().len() + rig.dev2.printed().len(), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn retry_failed_entries_only_uses_new_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let runs = runs(&rig);
        // Chunk 2 (the small labels on printer two) is refused once.
        let on = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        runs.refuse_chunk_for_tests(2, on.clone());
        let run = runs
            .start_pack(
                plan_list(&rig, 2, &rig.p1, &rig.p2, None).await,
                immediate(),
            )
            .await
            .unwrap();
        assert_eq!(
            run.drive_until_stable().await.unwrap(),
            BatchState::CompletedWithFailures
        );
        assert_eq!(rig.dev1.printed().len(), 4);
        assert_eq!(rig.dev2.printed().len(), 0);
        on.store(false, std::sync::atomic::Ordering::SeqCst);
        let r = run
            .retry_failed(RetryOptions::with_scope(RetryScope::Failed))
            .await
            .unwrap();
        assert_eq!((r.retried, r.new_chunks), (2, 1));
        assert_eq!(
            run.drive_until_stable().await.unwrap(),
            BatchState::Completed
        );
        // Printed entries were not printed again; the retried ones went to their own printer.
        assert_eq!(rig.dev1.printed().len(), 4);
        assert_eq!(rig.dev2.printed().len(), 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn media_change_within_a_run_holds_the_printer_until_confirmed() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        // Both roles on printer one: 50 x 30 mm labels, then 40 x 20 mm labels.
        let plan = plan_list(&rig, 2, &rig.p1, &rig.p1, None).await;
        assert!(
            plan.preview()
                .notices
                .iter()
                .any(|n| n.slug == "media-differs-same-printer"),
            "the plan warns (LP-815)"
        );
        let run = runs(&rig).start_pack(plan, immediate()).await.unwrap();
        let state = run.drive_until_stable().await.unwrap();
        assert_eq!(state, BatchState::Running);
        let held = run.held_printers().await;
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].0, rig.p1);
        assert_eq!(held[0].1.length, Some(reyin_model::units::Um(20000)));
        assert_eq!(
            rig.dev1.printed().len(),
            4,
            "the first media is done, the second waits"
        );
        run.resume_printer(&rig.p1).await.unwrap();
        assert_eq!(
            run.drive_until_stable().await.unwrap(),
            BatchState::Completed
        );
        assert_eq!(rig.dev1.printed().len(), 6);
    }

    // ---- restart with work in flight, and the two states a crash leaves -----------------------

    /// Wait until every job core holds has ended (real time, bounded; events wake the loop).
    async fn wait_jobs_done(rig: &Rig, expected: usize) {
        let mut events = rig.manager.events();
        for _ in 0..300 {
            let jobs = rig
                .manager
                .jobs(reyin_core::JobFilter {
                    limit: 100,
                    ..Default::default()
                })
                .await
                .unwrap();
            if jobs.len() == expected && jobs.iter().all(|j| j.state.is_terminal()) {
                return;
            }
            let _ = tokio::time::timeout(std::time::Duration::from_millis(50), events.recv()).await;
        }
        panic!("the jobs did not end");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn restart_after_chunks_were_submitted_prints_each_label_once() {
        let dir = tempfile::tempdir().unwrap();
        let id;
        let before;
        {
            let rig = open(dir.path()).await;
            let run = runs(&rig)
                .start_pack(
                    plan_list(&rig, 3, &rig.p1, &rig.p2, None).await,
                    immediate(),
                )
                .await
                .unwrap();
            id = run.id().clone();
            // One round: both printers have a chunk in flight (two lanes, two chunks).
            let out = run.drive().await.unwrap();
            assert_eq!(out.submitted, 2);
            wait_jobs_done(&rig, 2).await;
            before = (rig.dev1.printed().len(), rig.dev2.printed().len());
            assert_eq!(
                before,
                (6, 3),
                "the labels came out before the process died"
            );
            // The process dies here: the batch layer has not seen the jobs end.
            rig.manager.clone().shutdown().await.ok();
        }
        let rig = open(dir.path()).await;
        let runs = runs(&rig);
        let run = runs
            .recover()
            .await
            .unwrap()
            .loaded
            .into_iter()
            .find(|r| r.id() == &id)
            .unwrap();
        assert_eq!(run.state().await, BatchState::Paused);
        run.resume().await.unwrap();
        assert_eq!(
            run.drive_until_stable().await.unwrap(),
            BatchState::Completed
        );
        // Nothing was sent again: the new printers saw no label, and every entry is printed.
        assert_eq!(rig.dev1.printed().len() + rig.dev2.printed().len(), 0);
        assert!(
            run.entries()
                .await
                .iter()
                .all(|(_, s)| *s == RowState::Printed)
        );
        assert_eq!(
            rig.manager
                .jobs(reyin_core::JobFilter {
                    limit: 100,
                    ..Default::default()
                })
                .await
                .unwrap()
                .len(),
            2
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn persist_files_then_rows() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let run = runs(&rig)
            .start_pack(plan_list(&rig, 2, &rig.p1, &rig.p2, None).await, pending())
            .await
            .unwrap();
        // After the start the snapshot, the records and the row all exist.
        let spool = dir.path().join("spool").join(format!("batch-{}", run.id()));
        assert!(spool.join("template.json").is_file());
        assert!(spool.join("records.jsonl").is_file());
        assert!(
            rig.manager
                .batch_log()
                .info(run.id().as_str())
                .await
                .is_ok()
        );
        // A start that cannot create its row leaves no file behind: a plan for a printer core
        // does not know.
        struct Host;
        impl reyin_batch::PlanHost for Host {
            async fn automation_safe(
                &self,
                _: &reyin_model::ids::PrinterId,
            ) -> Result<bool, reyin_model::Error> {
                Ok(true)
            }
            async fn peek_counters(
                &self,
                _: &str,
            ) -> Result<std::collections::BTreeMap<String, i64>, reyin_model::Error> {
                Ok(Default::default())
            }
            async fn preflight_label(
                &self,
                _: &reyin_model::ids::PrinterId,
                _: &reyin_model::label::LabelDocument,
                _: &reyin_model::label::LabelDocument,
                _: &reyin_model::options::PrintOptions,
            ) -> Result<(), reyin_model::Error> {
                Ok(())
            }
        }
        let ghost = reyin_model::ids::PrinterId("ghost".into());
        let mut printers = std::collections::BTreeMap::new();
        printers.insert("a".to_owned(), ghost.clone());
        printers.insert("b".to_owned(), ghost);
        let spec =
            reyin_batch::pack::PackSpec::new(list_pack(), list_members(), printers, names(1));
        let plan = reyin_batch::pack::plan_pack(
            &Host,
            &reyin_templates::Engine::new(),
            spec,
            &BatchConfig::default(),
            reyin_batch::PlanOrigin::unattended(),
            &reyin_data::Budget::default(),
        )
        .await
        .unwrap();
        assert!(runs(&rig).start_pack(plan, immediate()).await.is_err());
        let dirs: Vec<_> = std::fs::read_dir(dir.path().join("spool"))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(dirs.len(), 1, "only the first run's directory remains");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn crash_between_files_and_rows() {
        // The spool files exist and the row does not: the state a crash between the two leaves.
        let dir = tempfile::tempdir().unwrap();
        {
            let rig = open(dir.path()).await;
            rig.manager.clone().shutdown().await.ok();
        }
        let orphan = dir
            .path()
            .join("spool")
            .join(format!("batch-{}", ulid::Ulid::new()));
        std::fs::create_dir_all(&orphan).unwrap();
        std::fs::write(orphan.join("template.json"), b"{}").unwrap();
        std::fs::write(orphan.join("records.jsonl"), b"{}\n").unwrap();
        let rig = open(dir.path()).await;
        assert!(
            !orphan.exists(),
            "a directory without a row is a crashed start and is swept"
        );
        let rec = runs(&rig).recover().await.unwrap();
        assert!(rec.loaded.is_empty() && rec.failed.is_empty());
        assert_eq!(rig.dev1.printed().len() + rig.dev2.printed().len(), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn row_without_file_fails_the_run() {
        let dir = tempfile::tempdir().unwrap();
        let id;
        {
            let rig = open(dir.path()).await;
            let run = runs(&rig)
                .start_pack(
                    plan_list(&rig, 2, &rig.p1, &rig.p2, None).await,
                    immediate(),
                )
                .await
                .unwrap();
            id = run.id().clone();
            rig.manager.clone().shutdown().await.ok();
        }
        std::fs::remove_file(
            dir.path()
                .join("spool")
                .join(format!("batch-{id}"))
                .join("records.jsonl"),
        )
        .unwrap();
        let rig = open(dir.path()).await;
        let rec = runs(&rig).recover().await.unwrap();
        assert_eq!(rec.failed, [id.to_string()]);
        assert_eq!(rig.dev1.printed().len() + rig.dev2.printed().len(), 0);
    }
}
