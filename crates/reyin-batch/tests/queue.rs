//! The print queue (LP1 section 7.4) on the simulator with two printers and two media sizes.
//! No hardware and no firmware.
#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

mod rig;

use reyin_batch::queue::{
    GroupPause, GroupState, ItemId, ItemState, LabelRequest, PartFate, PrintScope, QueueKind,
    QueueService, ReleaseOutcome,
};
use reyin_batch::{BatchConfig, BatchError, StartOptions};
use reyin_data::pack::SecretText;
use reyin_model::ids::PrinterId;
use reyin_model::label::LabelDocument;
use rig::*;
use serde_json::json;

mod queue {
    use super::*;

    fn queue(rig: &Rig) -> QueueService {
        QueueService::new(&rig.manager, BatchConfig::default()).unwrap()
    }

    /// A queue whose runs count as a person's host (test only). It holds a local-file plan; a typed
    /// plan is refused whatever the runs hold.
    fn person_queue(rig: &Rig) -> QueueService {
        let runs = reyin_batch::pack_run::PackRuns::new(&rig.manager, BatchConfig::default())
            .unwrap()
            .with_test_person_host();
        QueueService::with_runs(&rig.manager, runs).unwrap()
    }

    fn big() -> LabelDocument {
        template(
            json!([tvar("name", false)]),
            vec![text_el("t", "{{name}}", 40000, 20000)],
            50000,
            30000,
        )
    }

    fn small() -> LabelDocument {
        template(
            json!([tvar("name", false)]),
            vec![text_el("t", "{{name}}", 30000, 15000)],
            40000,
            20000,
        )
    }

    fn label(printer: &PrinterId, doc: LabelDocument, title: &str, copies: u32) -> LabelRequest {
        let mut r = LabelRequest::new(printer.clone(), doc, title);
        r.options.copies = Some(copies);
        let mut rec = reyin_data::Record::new();
        rec.insert("name".into(), "x".into());
        r.data = vec![rec];
        r
    }

    async fn states(q: &QueueService) -> Vec<(String, ItemState)> {
        q.list()
            .await
            .unwrap()
            .into_iter()
            .map(|i| (i.title, i.state))
            .collect()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn add_label_holds_job() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        let a = q.add_label(label(&rig.p1, big(), "a", 2)).await.unwrap();
        let b = q.add_label(label(&rig.p2, small(), "b", 1)).await.unwrap();
        // Held in core: nothing printed, jobs listed as held.
        assert_eq!(rig.manager.held_jobs().await.unwrap().len(), 2);
        let l = q.list().await.unwrap();
        assert_eq!(l.iter().map(|i| &i.id).collect::<Vec<_>>(), [&a, &b]);
        assert!(
            l.iter()
                .all(|i| i.kind == QueueKind::Label && i.state == ItemState::Pending)
        );
        assert_eq!(l[0].prints, 2);
        // Groups by printer.
        let g = q.groups().await.unwrap();
        assert_eq!(g.len(), 2);
        assert!(
            g.iter()
                .all(|g| g.state == GroupState::Running && g.items.len() == 1)
        );
        assert_eq!(rig.dev1.printed().len() + rig.dev2.printed().len(), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn add_pack_pending() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b);
        {
            let rig = open(dir.path()).await;
            let q = queue(&rig);
            a = q
                .add_label(label(&rig.p1, big(), "label", 1))
                .await
                .unwrap();
            b = q
                .add(
                    plan_list(&rig, 2, &rig.p1, &rig.p2, None).await,
                    StartOptions::default(),
                )
                .await
                .unwrap();
            let l = q.list().await.unwrap();
            assert_eq!(l[1].kind, QueueKind::Pack);
            assert_eq!(l[1].state, ItemState::Pending);
            assert_eq!(l[1].shares.len(), 2);
            assert_eq!(l[1].prints, 6);
            rig.manager.clone().shutdown().await.ok();
        }
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        q.recover().await.unwrap();
        let l = q.list().await.unwrap();
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].id.as_str(), a.as_str());
        assert_eq!(l[1].id.as_str(), b.as_str());
        assert!(l.iter().all(|i| i.state == ItemState::Pending));
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        // After a restart the size of a held label is unknown: the pack behind it waits for the
        // roll to be confirmed (unknown is not equal).
        let g = q.groups().await.unwrap();
        assert!(
            g.iter()
                .any(|g| matches!(g.state, GroupState::Paused(GroupPause::MediaChange { .. })))
        );
        q.resume_group(&rig.p1).await.unwrap();
        q.settle().await.unwrap();
        assert!(
            states(&q)
                .await
                .iter()
                .all(|(_, s)| *s == ItemState::Completed)
        );
        assert_eq!(rig.dev1.printed().len(), 1 + 4);
        assert_eq!(rig.dev2.printed().len(), 2);
    }

    /// Submit a two-copy job on printer one outside the queue and wait until it pauses.
    async fn paper_out_job(rig: &Rig) -> reyin_model::ids::JobId {
        let printer = rig.manager.printer(&rig.p1).await.unwrap();
        let options = reyin_model::options::PrintOptions {
            copies: Some(2),
            media_size: Some(reyin_model::media::MediaSize {
                width: reyin_model::units::Um(50000),
                length: Some(reyin_model::units::Um(30000)),
            }),
            ..Default::default()
        };
        let job = printer
            .submit(
                reyin_core::Document::Bytes {
                    format: reyin_core::DocumentFormat::Png,
                    data: reyin_fixtures::input("gradient_400x300.png").into(),
                },
                options,
            )
            .await
            .unwrap();
        for _ in 0..200 {
            if job.info().await.unwrap().state == reyin_core::JobState::Paused {
                return job.id();
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("the job outside the queue did not pause");
    }

    /// A started pack run whose chunk had not started at a restart: core holds that chunk job,
    /// and the queue shows the run once, not the chunk as a label item of its own. Printing it
    /// prints each label once.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_started_pack_comes_back_as_one_item() {
        let dir = tempfile::tempdir().unwrap();
        let (id, blocker);
        {
            // A job outside the queue pauses printer one (paper out after its first label), so
            // the run's chunk for printer one reaches core and waits there, not started.
            let rig = open_faulty(dir.path(), vec![reyin_sim::Fault::PaperOutAfterLabels(1)]).await;
            let q = queue(&rig);
            blocker = paper_out_job(&rig).await;
            id = q
                .add(
                    plan_list(&rig, 1, &rig.p1, &rig.p2, None).await,
                    StartOptions::default(),
                )
                .await
                .unwrap();
            q.print_all(PrintScope::All).await.unwrap();
            for _ in 0..100 {
                q.pump().await.unwrap();
                if rig.dev2.printed().len() == 1 && rig.dev1.printed().len() == 1 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert_eq!(rig.dev2.printed().len(), 1);
            assert_eq!(rig.dev1.printed().len(), 1);
            let jobs = rig
                .manager
                .jobs(reyin_core::JobFilter {
                    limit: 10,
                    ..Default::default()
                })
                .await
                .unwrap();
            assert!(
                jobs.iter().any(|j| !j.state.is_terminal()),
                "printer one's chunk waits in core: {jobs:?}"
            );
            rig.manager.clone().shutdown().await.ok();
        }
        let rig = open(dir.path()).await;
        let held = rig.manager.held_jobs().await.unwrap();
        assert_eq!(held.len(), 1, "the waiting chunk is held at the restart");
        let q = queue(&rig);
        q.recover().await.unwrap();
        let l = q.list().await.unwrap();
        assert_eq!(
            l.iter().map(|i| i.id.as_str()).collect::<Vec<_>>(),
            [id.as_str()],
            "the run once, no item for its chunk"
        );
        assert_eq!(rig.dev1.printed().len() + rig.dev2.printed().len(), 0);
        // The person ends the job that blocked printer one, then continues the run, which came
        // back paused.
        rig.manager
            .job(&blocker)
            .await
            .unwrap()
            .cancel()
            .await
            .unwrap();
        assert_eq!(states(&q).await[0].1, ItemState::Paused);
        q.runs().runs().pop().unwrap().resume().await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(states(&q).await[0].1, ItemState::Completed);
        assert_eq!(rig.dev1.printed().len(), 2);
        assert_eq!(rig.dev2.printed().len(), 0);
    }

    /// Wait until printer two's job is recorded as ended: a label on the device comes before
    /// that record, and a job still in flight at the shutdown comes back paused.
    async fn second_printer_done(rig: &Rig) {
        for _ in 0..200 {
            let jobs = rig
                .manager
                .jobs(reyin_core::JobFilter {
                    printer: Some(rig.p2.clone()),
                    limit: 10,
                    ..Default::default()
                })
                .await
                .unwrap();
            if !jobs.is_empty() && jobs.iter().all(|j| j.state.is_terminal()) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("printer two's job did not end");
    }

    /// A started pack run whose files are damaged while the app is closed: recovery fails the
    /// run, and its chunk job that core held at the restart is listed as an item that cannot be
    /// resumed, also after a second restart. Print all sends nothing of it; Remove cancels it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_run_that_fails_to_load_keeps_its_held_chunk_unprintable() {
        let dir = tempfile::tempdir().unwrap();
        let (id, blocker);
        {
            let rig = open_faulty(dir.path(), vec![reyin_sim::Fault::PaperOutAfterLabels(1)]).await;
            let q = queue(&rig);
            blocker = paper_out_job(&rig).await;
            id = q
                .add(
                    plan_list(&rig, 1, &rig.p1, &rig.p2, None).await,
                    StartOptions::default(),
                )
                .await
                .unwrap();
            q.print_all(PrintScope::All).await.unwrap();
            for _ in 0..100 {
                q.pump().await.unwrap();
                if rig.dev2.printed().len() == 1 && rig.dev1.printed().len() == 1 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            assert_eq!(rig.dev2.printed().len(), 1);
            second_printer_done(&rig).await;
            rig.manager.clone().shutdown().await.ok();
        }
        let run = id.as_str().strip_prefix("batch:").unwrap();
        let file = dir
            .path()
            .join("spool")
            .join(format!("batch-{run}"))
            .join("template.json");
        let mut bytes = std::fs::read(&file).unwrap();
        bytes[10] ^= 1;
        std::fs::write(&file, bytes).unwrap();
        // The run fails at the first start; at the second it is no longer among the runs to
        // load, and its chunk must still not print.
        {
            let rig = open(dir.path()).await;
            queue(&rig).recover().await.unwrap();
            rig.manager.clone().shutdown().await.ok();
        }
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        q.recover().await.unwrap();
        let chunks: Vec<_> = q
            .list()
            .await
            .unwrap()
            .into_iter()
            .filter(|i| i.id.as_str().starts_with("job:"))
            .collect();
        assert_eq!(chunks.len(), 1, "the held chunk stays reachable");
        assert_eq!(chunks[0].state, ItemState::NotResumable);
        // Printer one is free again: a released chunk would print now.
        rig.manager
            .job(&blocker)
            .await
            .unwrap()
            .cancel()
            .await
            .unwrap();
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len() + rig.dev2.printed().len(), 0);
        q.remove(&chunks[0].id).await.unwrap();
        let open: Vec<_> = rig
            .manager
            .held_jobs()
            .await
            .unwrap()
            .into_iter()
            .filter(|j| matches!(j.origin, reyin_core::JobOrigin::Batch { .. }))
            .collect();
        assert!(open.is_empty(), "Remove canceled it: {open:?}");
    }

    /// A started pack run whose own chunk stopped mid-print (paper out) and whose files are
    /// damaged while the app is closed: the paused chunk is listed as an item that cannot be
    /// resumed, and Remove cancels it, so no job of the run is left in core.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_paused_chunk_of_a_run_that_fails_to_load_is_removable() {
        let dir = tempfile::tempdir().unwrap();
        let id;
        {
            let rig = open_faulty(dir.path(), vec![reyin_sim::Fault::PaperOutAfterLabels(1)]).await;
            let q = queue(&rig);
            id = q
                .add(
                    plan_list(&rig, 1, &rig.p1, &rig.p2, None).await,
                    StartOptions::default(),
                )
                .await
                .unwrap();
            q.print_all(PrintScope::All).await.unwrap();
            for _ in 0..100 {
                q.pump().await.unwrap();
                if rig.dev1.printed().len() == 1 && rig.dev2.printed().len() == 1 {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            let paused = rig
                .manager
                .jobs(reyin_core::JobFilter {
                    states: vec![reyin_core::JobState::Paused],
                    limit: 10,
                    ..Default::default()
                })
                .await
                .unwrap();
            assert_eq!(paused.len(), 1, "printer one's chunk stopped mid-print");
            second_printer_done(&rig).await;
            rig.manager.clone().shutdown().await.ok();
        }
        let run = id.as_str().strip_prefix("batch:").unwrap();
        let file = dir
            .path()
            .join("spool")
            .join(format!("batch-{run}"))
            .join("template.json");
        let mut bytes = std::fs::read(&file).unwrap();
        bytes[10] ^= 1;
        std::fs::write(&file, bytes).unwrap();
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        q.recover().await.unwrap();
        let l = q.list().await.unwrap();
        assert_eq!(l.len(), 1, "the paused chunk is listed: {l:?}");
        assert_eq!(l[0].state, ItemState::NotResumable);
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len() + rig.dev2.printed().len(), 0);
        q.remove(&l[0].id).await.unwrap();
        let open: Vec<_> = rig
            .manager
            .jobs(reyin_core::JobFilter {
                limit: 50,
                ..Default::default()
            })
            .await
            .unwrap()
            .into_iter()
            .filter(|j| !j.state.is_terminal())
            .collect();
        assert!(open.is_empty(), "no job of the run left: {open:?}");
    }

    /// A held chunk job whose batch record is gone (the journal's clean-up removes old ended
    /// batches, never held jobs) is not known to belong to a plain batch: it is listed as an
    /// item that cannot be resumed, and Print all sends nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_held_chunk_without_a_batch_record_never_prints() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let printer = rig.manager.printer(&rig.p1).await.unwrap();
        let mut data = serde_json::Map::new();
        data.insert("name".into(), "x".into());
        printer
            .submit_with(reyin_core::SubmitRequest {
                document: reyin_core::Document::Label {
                    doc: Box::new(big()),
                    data: vec![data],
                },
                options: Default::default(),
                title: "orphan chunk".into(),
                origin: reyin_core::JobOrigin::Batch {
                    batch: reyin_batch::BatchId::new().to_string(),
                    chunk: 1,
                },
                hold: true,
                reprint_safe: false,
                contains_secrets: false,
                render_time: None,
                untrusted_values: true,
                value_source: Default::default(),
            })
            .await
            .unwrap();
        let q = queue(&rig);
        q.recover().await.unwrap();
        let l = q.list().await.unwrap();
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].state, ItemState::NotResumable);
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 0);
        q.remove(&l[0].id).await.unwrap();
        assert!(rig.manager.held_jobs().await.unwrap().is_empty());
    }

    /// Plan a plain batch of `labels` labels on printer one.
    async fn plan_plain(rig: &Rig, labels: usize, secret: bool) -> reyin_batch::BatchPlan {
        plan_chunked(rig, labels, secret, reyin_batch::limits::DEFAULT_CHUNK_SIZE).await
    }

    /// A plain batch of `labels` labels on printer one, `chunk_size` rows to a chunk.
    async fn plan_chunked(
        rig: &Rig,
        labels: usize,
        secret: bool,
        chunk_size: u32,
    ) -> reyin_batch::BatchPlan {
        let doc = big();
        let mapping = reyin_data::ColumnMapping::new(vec![reyin_data::ColumnBinding::new(
            "name",
            reyin_data::ColumnRef::ByHeader("name".into()),
        )]);
        let mut rows = reyin_data::map(
            &names(labels),
            &mapping,
            &doc.variables,
            &reyin_data::ValidateOptions::default(),
        )
        .unwrap();
        rows.contains_secrets = secret;
        let mut spec = reyin_batch::BatchSpec::new(
            reyin_batch::TemplateRef::Document(Box::new(doc)),
            rows,
            rig.p1.clone(),
        );
        spec.title = "plain".into();
        spec.chunk_size = chunk_size;
        reyin_batch::plan_batch(
            &reyin_batch::CorePlanHost::new(&rig.manager),
            &reyin_templates::Engine::new(),
            spec,
            &BatchConfig::default(),
            reyin_batch::PlanOrigin::unattended(),
            &reyin_data::Budget::default(),
        )
        .await
        .unwrap()
    }

    /// Start a real plain batch of one label on printer one and put it in `state`, with its
    /// chunk job held in core. Returns the batch id.
    async fn plain_batch_with_held_chunk(
        rig: &Rig,
        state: reyin_core::batch_log::BatchState,
    ) -> String {
        let plan = plan_plain(rig, 1, false).await;
        let store = reyin_batch::CoreStore::new(&rig.manager);
        let id = store
            .start_batch(&plan, reyin_batch::BatchState::Running)
            .await
            .unwrap()
            .id
            .to_string();
        let log = rig.manager.batch_log();
        log.set_state(&id, state, None, None).await.unwrap();
        let mut data = serde_json::Map::new();
        data.insert("name".into(), "x".into());
        rig.manager
            .printer(&rig.p1)
            .await
            .unwrap()
            .submit_with(reyin_core::SubmitRequest {
                document: reyin_core::Document::Label {
                    doc: Box::new(big()),
                    data: vec![data],
                },
                options: Default::default(),
                title: "plain chunk".into(),
                origin: reyin_core::JobOrigin::Batch {
                    batch: id.clone(),
                    chunk: 1,
                },
                hold: true,
                reprint_safe: false,
                contains_secrets: false,
                render_time: None,
                untrusted_values: true,
                value_source: Default::default(),
            })
            .await
            .unwrap();
        id
    }

    /// Recovery fails a plain batch whose files cannot be trusted and keeps its jobs: nothing of
    /// it is sent again, so its held chunk cannot be resumed; Remove still cancels it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_held_chunk_of_a_failed_plain_batch_never_prints() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        plain_batch_with_held_chunk(&rig, reyin_core::batch_log::BatchState::Failed).await;
        let q = queue(&rig);
        q.recover().await.unwrap();
        let l = q.list().await.unwrap();
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].state, ItemState::NotResumable);
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 0);
        q.remove(&l[0].id).await.unwrap();
        assert!(rig.manager.held_jobs().await.unwrap().is_empty());
    }

    /// The held chunk of an unfinished plain batch stays reachable and printable.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_held_chunk_of_a_paused_plain_batch_stays_printable() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        plain_batch_with_held_chunk(&rig, reyin_core::batch_log::BatchState::Paused).await;
        let q = queue(&rig);
        q.recover().await.unwrap();
        assert_eq!(q.list().await.unwrap()[0].state, ItemState::Pending);
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 1);
    }

    /// The list print itself is still paused and can go on, so Clear leaves its waiting part
    /// alone. Once the part has printed it is cleared like any other item.
    #[tokio::test(flavor = "multi_thread")]
    async fn clear_keeps_the_waiting_part_of_an_unfinished_plain_batch() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        plain_batch_with_held_chunk(&rig, reyin_core::batch_log::BatchState::Paused).await;
        let q = queue(&rig);
        q.recover().await.unwrap();
        q.add_label(label(&rig.p1, big(), "own", 1)).await.unwrap();
        q.clear().await.unwrap();
        assert_eq!(
            states(&q).await,
            [("plain chunk".to_owned(), ItemState::Pending)]
        );
        assert_eq!(rig.manager.held_jobs().await.unwrap().len(), 1);
        assert_eq!(rig.dev1.printed().len(), 0);
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 1);
        q.clear().await.unwrap();
        assert!(q.list().await.unwrap().is_empty());
    }

    /// Start a plain batch of three labels with secret values, which printer one leaves paused
    /// after the first label (out of paper).
    async fn secret_batch_out_of_paper(
        rig: &Rig,
    ) -> reyin_batch::Runner<reyin_batch::CoreStore, reyin_batch::CoreRunnerHost> {
        batch_out_of_paper(rig, true, ONE_CHUNK).await
    }

    /// Rows to a chunk that keep a batch of a few labels in one chunk.
    const ONE_CHUNK: u32 = reyin_batch::limits::DEFAULT_CHUNK_SIZE;

    /// Start a plain batch of three labels, `chunk_size` rows to a chunk, which printer one leaves
    /// paused after the first label (out of paper).
    async fn batch_out_of_paper(
        rig: &Rig,
        secret: bool,
        chunk_size: u32,
    ) -> reyin_batch::Runner<reyin_batch::CoreStore, reyin_batch::CoreRunnerHost> {
        let plan = plan_chunked(rig, 3, secret, chunk_size).await;
        let store = reyin_batch::CoreStore::new(&rig.manager);
        let host = reyin_batch::CoreRunnerHost::new(&rig.manager);
        let running = reyin_batch::BatchState::Running;
        let id = store.start_batch(&plan, running).await.unwrap().id;
        host.prime(&id, &plan);
        let setup = reyin_batch::RunnerSetup::from_plan(id.clone(), &plan, &BatchConfig::default());
        let mut runner =
            reyin_batch::Runner::new(store, host, setup, plan.chunks().to_vec(), running).unwrap();
        for _ in 0..200 {
            runner.drive().await.unwrap();
            if runner.state() == reyin_batch::BatchState::Paused {
                return runner;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        panic!("the batch did not pause");
    }

    /// The queue may load while a list print with secret values waits for paper in the same
    /// process. Its values are still in memory, so it is not lost: the queue does not list its
    /// job, and Clear does not end it.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_secret_list_print_that_still_runs_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open_faulty(dir.path(), vec![reyin_sim::Fault::PaperOutAfterLabels(1)]).await;
        let mut batch = secret_batch_out_of_paper(&rig).await;
        let q = queue(&rig);
        q.recover().await.unwrap();
        assert_eq!(states(&q).await, []);
        q.clear().await.unwrap();
        batch.drive().await.unwrap();
        assert_eq!(batch.state(), reyin_batch::BatchState::Paused);
        assert_eq!(batch.counts().interrupted, 0);
        batch.cancel().await.unwrap();
    }

    /// After a restart the values are gone, whichever recovery runs first: the part of a secret
    /// list print can only be removed.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_secret_list_print_is_lost_after_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        {
            let rig = open_faulty(dir.path(), vec![reyin_sim::Fault::PaperOutAfterLabels(1)]).await;
            drop(secret_batch_out_of_paper(&rig).await);
            rig.manager.clone().shutdown().await.ok();
        }
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        q.recover().await.unwrap();
        let l = q.list().await.unwrap();
        assert_eq!(l[0].state, ItemState::NotResumable);
        assert_eq!(l[0].part.unwrap().fate, PartFate::Lost);
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 0);
        q.clear().await.unwrap();
        assert!(q.list().await.unwrap().is_empty());
    }

    /// Open the app again after more than a day: core keeps a paused job for 24 hours, so its
    /// expiry is moved into the past in the journal while the app is closed (no real waiting).
    /// Returns once core holds the job as expired.
    async fn open_a_day_later(dir: &std::path::Path) -> Rig {
        let journal = rusqlite::Connection::open(dir.join("journal.sqlite")).unwrap();
        let aged = journal
            .execute("UPDATE jobs SET expires_at = 1 WHERE state = 'paused'", [])
            .unwrap();
        assert_eq!(aged, 1, "one job was paused when the app closed");
        drop(journal);
        let rig = open(dir).await;
        // Woken by core's events, never by a timer; the time limit only stops a test that hangs.
        let mut events = rig.manager.events();
        loop {
            let held = rig.manager.held_jobs().await.unwrap();
            if held
                .iter()
                .any(|j| j.pause_reason == Some(reyin_core::PauseReason::Expired))
            {
                return rig;
            }
            let next = tokio::time::timeout(std::time::Duration::from_secs(30), events.recv());
            next.await.expect("core did not hold the expired job").ok();
        }
    }

    /// A list print that ran out of paper after its first label, and the app was closed for more
    /// than a day. Core no longer resumes the job, and releasing it would start it again at its
    /// first label, which already printed. So the part can only be removed: Print all sends
    /// nothing, the batch itself never sends it again, and Clear takes it out.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_expired_part_of_a_plain_batch_never_prints_again() {
        let dir = tempfile::tempdir().unwrap();
        {
            let rig = open_faulty(dir.path(), vec![reyin_sim::Fault::PaperOutAfterLabels(1)]).await;
            drop(batch_out_of_paper(&rig, false, ONE_CHUNK).await);
            assert_eq!(rig.dev1.printed().len(), 1);
            rig.manager.clone().shutdown().await.ok();
        }
        let rig = open_a_day_later(dir.path()).await;
        let q = queue(&rig);
        q.recover().await.unwrap();
        let l = q.list().await.unwrap();
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].state, ItemState::NotResumable);
        let part = l[0].part.unwrap();
        assert_eq!(part.fate, PartFate::Lost);
        assert!(!part.holds_printer, "core prints other jobs beside it");
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 0);
        q.clear().await.unwrap();
        assert!(q.list().await.unwrap().is_empty());
        assert!(rig.manager.held_jobs().await.unwrap().is_empty());
    }

    /// The same with two chunks: the second was waiting in core behind the first when the app
    /// closed, and core holds it since the restart. It would print after the labels the expired
    /// part never sent, and its batch never sends it, so it is not offered as a waiting part of a
    /// batch that can go on: Print all sends neither, the batch recovered and resumed sends
    /// neither, and Clear takes both out.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_part_behind_an_expired_part_never_prints_after_the_gap() {
        let dir = tempfile::tempdir().unwrap();
        {
            let rig = open_faulty(dir.path(), vec![reyin_sim::Fault::PaperOutAfterLabels(1)]).await;
            drop(batch_out_of_paper(&rig, false, 2).await);
            assert_eq!(rig.dev1.printed().len(), 1);
            rig.manager.clone().shutdown().await.ok();
        }
        let rig = open_a_day_later(dir.path()).await;
        let q = queue(&rig);
        q.recover().await.unwrap();
        let l = q.list().await.unwrap();
        assert_eq!(l.len(), 2, "both chunks are listed");
        for item in &l {
            assert_eq!(item.state, ItemState::NotResumable, "{}", item.title);
            assert_eq!(item.part.unwrap().fate, PartFate::Lost);
        }
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 0);
        // The batch itself, recovered and resumed by a person, sends nothing after the gap.
        let store = reyin_batch::CoreStore::new(&rig.manager);
        let host = reyin_batch::CoreRunnerHost::new(&rig.manager);
        let b = store
            .load_unfinished(&BatchConfig::default())
            .await
            .unwrap()
            .remove(0);
        let mut r = reyin_batch::Runner::recover(store, host, b.setup, b.recovered)
            .await
            .unwrap();
        r.resume().await.unwrap();
        for _ in 0..3 {
            r.drive().await.unwrap();
        }
        assert_eq!(r.state(), reyin_batch::BatchState::Paused);
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 0);
        q.clear().await.unwrap();
        assert!(q.list().await.unwrap().is_empty());
        assert!(rig.manager.held_jobs().await.unwrap().is_empty());
    }

    /// The same for a label of the queue: it ran out of paper after its first copy, and the app was
    /// closed for more than a day. Releasing it would print the first copy again, so it can only be
    /// removed.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_expired_label_never_prints_again() {
        let dir = tempfile::tempdir().unwrap();
        {
            let rig = open_faulty(dir.path(), vec![reyin_sim::Fault::PaperOutAfterLabels(1)]).await;
            let q = queue(&rig);
            q.add_label(label(&rig.p1, big(), "two copies", 2))
                .await
                .unwrap();
            q.print_all(PrintScope::All).await.unwrap();
            q.settle().await.unwrap();
            assert_eq!(states(&q).await[0].1, ItemState::Paused);
            assert_eq!(rig.dev1.printed().len(), 1);
            rig.manager.clone().shutdown().await.ok();
        }
        let rig = open_a_day_later(dir.path()).await;
        let q = queue(&rig);
        q.recover().await.unwrap();
        let l = q.list().await.unwrap();
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].state, ItemState::NotResumable);
        assert_eq!(l[0].part, None);
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 0);
        q.clear().await.unwrap();
        assert!(q.list().await.unwrap().is_empty());
        assert!(rig.manager.held_jobs().await.unwrap().is_empty());
    }

    fn batch_file(dir: &std::path::Path, batch: &str, name: &str) -> std::path::PathBuf {
        dir.join("spool").join(format!("batch-{batch}")).join(name)
    }

    fn damage(file: &std::path::Path) {
        let mut bytes = std::fs::read(file).unwrap();
        bytes[10] ^= 1;
        std::fs::write(file, bytes).unwrap();
    }

    /// The rule holds whichever recovery runs first: a program that loads the queue before the
    /// plain batches gets the same answer for a batch whose files are damaged.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_damaged_plain_batch_never_prints_when_the_queue_loads_first() {
        use reyin_core::batch_log::BatchState;
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let id = plain_batch_with_held_chunk(&rig, BatchState::Paused).await;
        damage(&batch_file(dir.path(), &id, "template.json"));
        let q = queue(&rig);
        q.recover().await.unwrap();
        assert_eq!(states(&q).await[0].1, ItemState::NotResumable);
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 0);
        // The queue only looked: failing the batch stays the work of the batch recovery.
        let store = reyin_batch::CoreStore::new(&rig.manager);
        assert_eq!(
            store.log().info(&id).await.unwrap().state,
            BatchState::Paused
        );
        let rec = store.recover(&BatchConfig::default()).await.unwrap();
        assert_eq!(rec.failed.len(), 1);
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 0);
    }

    /// A plain batch the person was stopping when the app closed sends nothing more, also when
    /// no batch recovery ran before the queue loaded.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_held_chunk_of_a_plain_batch_being_stopped_never_prints() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        plain_batch_with_held_chunk(&rig, reyin_core::batch_log::BatchState::Canceling).await;
        let q = queue(&rig);
        q.recover().await.unwrap();
        assert_eq!(states(&q).await[0].1, ItemState::NotResumable);
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 0);
    }

    /// Print a two-printer pack and close the app while its part for printer one waits: held
    /// behind another job (`mid_print` false), or cut off after its first of two labels (true).
    /// Printer two's label is out. Returns the run's id and the job in front of it.
    async fn close_with_a_waiting_part(
        dir: &std::path::Path,
        mid_print: bool,
    ) -> (String, Option<reyin_model::ids::JobId>) {
        let rig = open_faulty(dir, vec![reyin_sim::Fault::PaperOutAfterLabels(1)]).await;
        let q = queue(&rig);
        let blocker = if mid_print {
            None
        } else {
            Some(paper_out_job(&rig).await)
        };
        let id = q
            .add(
                plan_list(&rig, 1, &rig.p1, &rig.p2, None).await,
                StartOptions::default(),
            )
            .await
            .unwrap();
        q.print_all(PrintScope::All).await.unwrap();
        for _ in 0..100 {
            q.pump().await.unwrap();
            if rig.dev1.printed().len() == 1 && rig.dev2.printed().len() == 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(rig.dev1.printed().len(), 1);
        second_printer_done(&rig).await;
        rig.manager.clone().shutdown().await.ok();
        let run = id.as_str().strip_prefix("batch:").unwrap().to_owned();
        (run, blocker)
    }

    /// Make a file unreadable, a fault that proves nothing about its content. False when the
    /// tests run as root, which ignores the mode: then there is no fault to inject.
    #[cfg(unix)]
    fn make_unreadable(file: &std::path::Path) -> bool {
        set_mode(file, 0o000);
        std::fs::read(file).is_err()
    }

    #[cfg(unix)]
    fn set_mode(file: &std::path::Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(file, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// A run whose files cannot be read for a moment is put off, not failed: a later start loads
    /// it. Clear leaves its held part alone, so that start still prints every label once, and
    /// only after the person continues.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn clear_keeps_a_part_that_a_later_start_can_recover() {
        let dir = tempfile::tempdir().unwrap();
        let (run, blocker) = close_with_a_waiting_part(dir.path(), false).await;
        let file = batch_file(dir.path(), &run, "template.json");
        if !make_unreadable(&file) {
            return;
        }
        {
            let rig = open(dir.path()).await;
            let blocker = rig.manager.job(&blocker.unwrap()).await.unwrap();
            blocker.cancel().await.unwrap();
            let q = queue(&rig);
            q.recover().await.unwrap();
            assert_eq!(states(&q).await[0].1, ItemState::NotResumable);
            q.print_all(PrintScope::All).await.unwrap();
            q.clear().await.unwrap();
            q.settle().await.unwrap();
            let l = q.list().await.unwrap();
            assert_eq!(l.len(), 1, "Clear left the part");
            let part = l[0].part.unwrap();
            assert_eq!(part.fate, PartFate::MayRecover);
            assert!(!part.holds_printer);
            assert_eq!(rig.manager.held_jobs().await.unwrap().len(), 1);
            assert_eq!(rig.dev1.printed().len() + rig.dev2.printed().len(), 0);
            rig.manager.clone().shutdown().await.ok();
        }
        set_mode(&file, 0o600);
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        q.recover().await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len() + rig.dev2.printed().len(), 0);
        assert_eq!(states(&q).await, [("twin".to_owned(), ItemState::Paused)]);
        q.runs().runs().pop().unwrap().resume().await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(states(&q).await[0].1, ItemState::Completed);
        assert_eq!(rig.dev1.printed().len(), 2);
        assert_eq!(rig.dev2.printed().len(), 0);
    }

    /// Remove names one item, so it does give up a part that could have been recovered.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    async fn remove_gives_up_a_part_that_a_later_start_could_recover() {
        let dir = tempfile::tempdir().unwrap();
        let (run, _) = close_with_a_waiting_part(dir.path(), false).await;
        if !make_unreadable(&batch_file(dir.path(), &run, "template.json")) {
            return;
        }
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        q.recover().await.unwrap();
        let part = q.list().await.unwrap()[0].id.clone();
        q.remove(&part).await.unwrap();
        assert!(q.list().await.unwrap().is_empty());
        q.settle().await.unwrap();
        assert!(rig.manager.held_jobs().await.unwrap().is_empty());
        assert_eq!(rig.dev1.printed().len(), 0);
    }

    /// A part cut off mid-print whose run can never go on keeps its printer waiting. A label
    /// released for that printer stays pending (so it can still be taken back) until the person
    /// removes the part; then the printer is free.
    #[tokio::test(flavor = "multi_thread")]
    async fn removing_a_stranded_paused_part_frees_its_printer() {
        let dir = tempfile::tempdir().unwrap();
        let (run, _) = close_with_a_waiting_part(dir.path(), true).await;
        damage(&batch_file(dir.path(), &run, "template.json"));
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        q.recover().await.unwrap();
        let l = q.list().await.unwrap();
        let stranded = l[0].part.unwrap();
        assert_eq!(stranded.fate, PartFate::Lost);
        assert!(stranded.holds_printer);
        let part = l[0].id.clone();
        q.add_label(label(&rig.p1, big(), "next", 1)).await.unwrap();
        q.print_all(PrintScope::All).await.unwrap();
        for _ in 0..10 {
            q.pump().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        assert_eq!(states(&q).await[1], ("next".to_owned(), ItemState::Pending));
        assert_eq!(rig.dev1.printed().len(), 0);
        q.remove(&part).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(
            states(&q).await,
            [("next".to_owned(), ItemState::Completed)]
        );
        assert_eq!(rig.dev1.printed().len(), 1, "the label, nothing of the run");
    }

    /// Clear takes out a part whose run is lost for good, which frees its printer too.
    #[tokio::test(flavor = "multi_thread")]
    async fn clear_removes_a_part_whose_run_is_lost() {
        let dir = tempfile::tempdir().unwrap();
        let (run, _) = close_with_a_waiting_part(dir.path(), true).await;
        damage(&batch_file(dir.path(), &run, "template.json"));
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        q.recover().await.unwrap();
        q.clear().await.unwrap();
        q.settle().await.unwrap();
        assert!(q.list().await.unwrap().is_empty());
        assert_eq!(rig.dev1.printed().len(), 0);
        q.add_label(label(&rig.p1, big(), "next", 1)).await.unwrap();
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn print_all_order_per_printer() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        q.add_label(label(&rig.p1, big(), "first", 1))
            .await
            .unwrap();
        q.add_label(label(&rig.p2, small(), "other-printer", 1))
            .await
            .unwrap();
        q.add_label(label(&rig.p1, big(), "second", 1))
            .await
            .unwrap();
        q.print_all(PrintScope::All).await.unwrap();
        let s = states(&q).await;
        // The first item of each printer is released at once; the second of printer one waits
        // for the first (it shares the printer) (LP-413).
        assert_ne!(s[0].1, ItemState::Pending);
        assert_ne!(s[1].1, ItemState::Pending);
        assert_eq!(s[2].1, ItemState::Pending);
        q.settle().await.unwrap();
        assert!(
            states(&q)
                .await
                .iter()
                .all(|(_, s)| *s == ItemState::Completed)
        );
        assert_eq!(rig.dev1.printed().len(), 2);
        assert_eq!(rig.dev2.printed().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn failure_pauses_group_only() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        // Chunk 1 (the big labels on printer one) of the pack is refused.
        let on = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        q.runs().refuse_chunk_for_tests(1, on.clone());
        q.add(
            plan_list(&rig, 1, &rig.p1, &rig.p2, None).await,
            StartOptions::default(),
        )
        .await
        .unwrap();
        q.add_label(label(&rig.p1, big(), "after-on-one", 1))
            .await
            .unwrap();
        q.add_label(label(&rig.p2, small(), "after-on-two", 1))
            .await
            .unwrap();
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        let s = states(&q).await;
        assert_eq!(s[0].1, ItemState::Failed);
        // Printer one waits; printer two went on.
        assert_eq!(s[1].1, ItemState::Pending);
        assert_eq!(s[2].1, ItemState::Completed);
        let g = q.groups().await.unwrap();
        let one = g.iter().find(|g| g.printer == rig.p1).unwrap();
        assert_eq!(one.state, GroupState::Paused(GroupPause::Error));
        let two = g.iter().find(|g| g.printer == rig.p2).unwrap();
        assert_eq!(two.state, GroupState::Running);
        // A run is never resumed by `resume_item`: that would submit its waiting chunks without
        // a confirmation token. It is refused and nothing is printed.
        let run_id = q
            .list()
            .await
            .unwrap()
            .into_iter()
            .find(|i| i.kind == QueueKind::Pack)
            .expect("the pack")
            .id;
        let printed_before = rig.dev1.printed().len() + rig.dev2.printed().len();
        assert!(matches!(
            q.resume_item(&run_id).await,
            Err(BatchError::InvalidSpec { field: "item-run" })
        ));
        q.settle().await.unwrap();
        assert_eq!(
            rig.dev1.printed().len() + rig.dev2.printed().len(),
            printed_before,
            "resume_item sent a chunk outside the confirmation"
        );
        assert_eq!(states(&q).await[0].1, ItemState::Failed);
        assert_eq!(
            q.list().await.unwrap()[0].failure.as_deref(),
            Some("run failed")
        );
        // The run's own retry (its panel's Retry failed) puts it back to work; once it is no
        // longer Failed the stale reason is cleared, so the drawer cannot offer a stale Try
        // again for it.
        on.store(false, std::sync::atomic::Ordering::SeqCst);
        let run_batch = run_id
            .as_str()
            .strip_prefix("batch:")
            .expect("a run id")
            .parse::<reyin_batch::BatchId>()
            .expect("a batch id");
        let run = q.runs().run(&run_batch).expect("the run");
        run.retry_failed(reyin_batch::RetryOptions::default())
            .await
            .unwrap();
        q.settle().await.unwrap();
        let stale = q.list().await.unwrap();
        assert_ne!(stale[0].state, ItemState::Failed, "the retry is under way");
        assert_eq!(
            stale[0].failure, None,
            "the stale failure is cleared before the release"
        );
        // `queue_resume_item` is still refused while the run is active: it never resumes a run.
        assert!(matches!(
            q.resume_item(&run_id).await,
            Err(BatchError::InvalidSpec { field: "item-run" })
        ));
        q.resume_group(&rig.p1).await.unwrap();
        q.settle().await.unwrap();
        let after = q.list().await.unwrap();
        assert_eq!(
            after[0].state,
            ItemState::Completed,
            "the retried run completed"
        );
        assert_eq!(after[0].failure, None, "the stale failure is cleared");
        assert_eq!(states(&q).await[1].1, ItemState::Completed);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn media_change_holds_group() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        q.add_label(label(&rig.p1, big(), "50x30", 1))
            .await
            .unwrap();
        q.add_label(label(&rig.p1, small(), "40x20", 1))
            .await
            .unwrap();
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        let s = states(&q).await;
        assert_eq!(s[0].1, ItemState::Completed);
        assert_eq!(
            s[1].1,
            ItemState::Pending,
            "the second size waits for the roll"
        );
        let g = q.groups().await.unwrap();
        match &g[0].state {
            GroupState::Paused(GroupPause::MediaChange { size, .. }) => {
                assert_eq!(size.length, Some(reyin_model::units::Um(20000)));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(rig.dev1.printed().len(), 1);
        q.resume_group(&rig.p1).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 2);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn media_change_within_run() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        q.add(
            plan_list(&rig, 1, &rig.p1, &rig.p1, None).await,
            StartOptions::default(),
        )
        .await
        .unwrap();
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        let g = q.groups().await.unwrap();
        assert!(matches!(
            g[0].state,
            GroupState::Paused(GroupPause::MediaChange { .. })
        ));
        assert_eq!(rig.dev1.printed().len(), 2);
        q.resume_group(&rig.p1).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(states(&q).await[0].1, ItemState::Completed);
        assert_eq!(rig.dev1.printed().len(), 3);
    }

    // ---- editing -------------------------------------------------------------------------

    #[tokio::test(flavor = "multi_thread")]
    async fn move_item() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        let a = q.add_label(label(&rig.p1, big(), "a", 1)).await.unwrap();
        let b = q.add_label(label(&rig.p1, big(), "b", 1)).await.unwrap();
        let c = q
            .add(
                plan_list(&rig, 1, &rig.p1, &rig.p2, None).await,
                StartOptions::default(),
            )
            .await
            .unwrap();
        q.move_item(&c, Some(&a)).await.unwrap();
        let ids: Vec<_> = q.list().await.unwrap().into_iter().map(|i| i.id).collect();
        assert_eq!(ids, [c.clone(), a.clone(), b.clone()]);
        // The order is the journal's: a restart keeps it.
        let held = rig.manager.held_jobs().await.unwrap();
        assert_eq!(held.len(), 2);
        q.remove(&a).await.unwrap();
        q.remove(&c).await.unwrap();
        let l = q.list().await.unwrap();
        assert_eq!(l.len(), 1);
        assert_eq!(
            rig.manager.held_jobs().await.unwrap().len(),
            1,
            "the canceled job left the held list"
        );
        // The pack's batch and spool are gone.
        assert!(
            rig.manager
                .batch_log()
                .load_unfinished()
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn set_copies_resubmits_keeps_position() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        let a = q.add_label(label(&rig.p1, big(), "a", 1)).await.unwrap();
        let b = q.add_label(label(&rig.p1, big(), "b", 1)).await.unwrap();
        let pack = q
            .add(
                plan_list(&rig, 1, &rig.p1, &rig.p2, None).await,
                StartOptions::default(),
            )
            .await
            .unwrap();
        // A batch or pack item refuses (LP-412).
        assert!(matches!(
            q.set_copies(&pack, 3).await,
            Err(BatchError::InvalidSpec { .. })
        ));
        assert!(q.set_copies(&a, 0).await.is_err());
        let change = q.set_copies(&a, 3).await.unwrap();
        assert!(!change.counter_gap);
        let l = q.list().await.unwrap();
        // The position is kept and the copies changed.
        assert_eq!(l[0].title, "a");
        assert_eq!(l[0].prints, 3);
        assert_eq!(l[1].id, b);
        q.print_all(PrintScope::Printer(rig.p1.clone()))
            .await
            .unwrap();
        q.settle().await.unwrap();
        // The pack uses both printers and only printer one was asked: it stays pending.
        assert_eq!(rig.dev1.printed().len(), 3 + 1);
        assert_eq!(q.list().await.unwrap()[2].state, ItemState::Pending);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn set_copies_counter_gap() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        let mut doc = reyin_templates::builtin::get("builtin:asset-tag").unwrap();
        let mut v = serde_json::to_value(&doc).unwrap();
        v["media"]["size"]["width"] = 40000.into();
        let els = v["elements"].as_array_mut().unwrap();
        els.retain(|e| e["id"] != "asset-barcode");
        for e in els {
            match e["id"].as_str().unwrap() {
                "asset-qr" => e["frame"]["x"] = 24000.into(),
                "owner-line" => {
                    e["fit"] = "clip".into();
                    e["frame"]["w"] = 20000.into();
                }
                "seq-no" => e["frame"]["w"] = 20000.into(),
                _ => {}
            }
        }
        doc = serde_json::from_value(v).unwrap();
        let tid = doc.id.to_string();
        let mut r = LabelRequest::new(rig.p1.clone(), doc, "tag");
        r.options.copies = Some(2);
        let mut rec = reyin_templates::builtin::sample("builtin:asset-tag").unwrap();
        rec.insert("owner".into(), "someone".into());
        r.data = vec![rec];
        let item = q.add_label(r).await.unwrap();
        let after_add = rig.manager.peek_counters(&tid).await.unwrap().next;
        let change = q.set_copies(&item, 3).await.unwrap();
        assert!(change.counter_gap);
        let after = rig.manager.peek_counters(&tid).await.unwrap().next;
        // The values the first job used (2) were not returned: the counter moved on by 3 more.
        let name = after_add.keys().next().unwrap();
        assert_eq!(after[name] - after_add[name], 3);
        let l = q.list().await.unwrap();
        assert_eq!(
            l[0].counter_note,
            Some(reyin_batch::queue::CounterNote::AssignedWhenAdded)
        );
    }

    // ---- limits ----------------------------------------------------------------------------

    #[tokio::test(flavor = "multi_thread")]
    async fn limits_items() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        q.set_limits(reyin_batch::queue::QueueLimits::new(2, 100, 1 << 30))
            .await;
        q.add_label(label(&rig.p1, big(), "a", 1)).await.unwrap();
        q.add_label(label(&rig.p1, big(), "c", 1)).await.unwrap();
        assert!(matches!(
            q.add_label(label(&rig.p1, big(), "d", 1)).await,
            Err(BatchError::TooLarge {
                what: "queue-items",
                ..
            })
        ));
        assert_eq!(
            rig.manager.held_jobs().await.unwrap().len(),
            2,
            "nothing was submitted for a refused item"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn limits_prints() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        q.set_limits(reyin_batch::queue::QueueLimits::new(10, 5, 1 << 30))
            .await;
        q.add_label(label(&rig.p1, big(), "a", 2)).await.unwrap();
        assert!(matches!(
            q.add_label(label(&rig.p1, big(), "b", 4)).await,
            Err(BatchError::TooLarge {
                what: "queue-prints",
                ..
            })
        ));
        assert_eq!(rig.manager.held_jobs().await.unwrap().len(), 1);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn limits_spool() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        q.set_limits(reyin_batch::queue::QueueLimits::new(10, 100, 10))
            .await;
        assert!(matches!(
            q.add_label(label(&rig.p1, big(), "e", 1)).await,
            Err(BatchError::TooLarge {
                what: "queue-spool",
                ..
            })
        ));
        assert!(rig.manager.held_jobs().await.unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pending_not_active() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        // Twelve pending runs are fine: only running runs count toward the eight.
        for _ in 0..12 {
            q.add(
                plan_list(&rig, 1, &rig.p1, &rig.p2, None).await,
                StartOptions::default(),
            )
            .await
            .unwrap();
        }
        assert!(
            q.list()
                .await
                .unwrap()
                .iter()
                .all(|i| i.state == ItemState::Pending)
        );
    }

    // ---- secrets ---------------------------------------------------------------------------

    #[tokio::test(flavor = "multi_thread")]
    async fn a_typed_plan_never_queues_whatever_the_runs_hold() {
        // P-4: the refusal does not depend on the run service. Even runs that count as a
        // person's host refuse a typed plan at `add`, before any secret is held.
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        for q in [person_queue(&rig), queue(&rig)] {
            let plan = plan_keys(&rig, person(), "keys", None, Some(CANARY))
                .await
                .unwrap();
            let mut o = StartOptions::default();
            o.secret_transport_ack = true;
            let r = q.add(plan, o).await;
            assert!(
                matches!(r, Err(BatchError::InvalidSpec { field: "origin" })),
                "{r:?}"
            );
            assert!(q.list().await.unwrap().is_empty());
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_item_awaiting_and_pause() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = person_queue(&rig);
        let plan = plan_keys_filed(&rig, "keys", None, None).await.unwrap();
        let mut o = StartOptions::default();
        o.secret_transport_ack = true;
        let item = q.add(plan, o).await.unwrap();
        let l = q.list().await.unwrap();
        assert_eq!(l[0].state, ItemState::AwaitingSecret);
        assert!(l[0].secret);
        q.print_all(PrintScope::All).await.unwrap();
        // Releasing never asks by itself: the group pauses naming the item (LP-821).
        let g = q.groups().await.unwrap();
        assert!(g
        .iter()
        .any(|g| matches!(&g.state, GroupState::Paused(GroupPause::NeedsSecret { item: i }) if *i == item)));
        assert_eq!(rig.dev1.printed().len() + rig.dev2.printed().len(), 0);
        q.supply_secret(
            &item,
            "private",
            "key_text",
            SecretText::from_prompt(CANARY, false).unwrap(),
        )
        .await
        .unwrap();
        q.settle().await.unwrap();
        assert_eq!(q.list().await.unwrap()[0].state, ItemState::Completed);
        assert_eq!(rig.dev1.printed().len() + rig.dev2.printed().len(), 3);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_item_expires() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = person_queue(&rig);
        let plan = plan_keys_filed(&rig, "keys", None, None).await.unwrap();
        let mut o = StartOptions::default();
        o.secret_transport_ack = true;
        q.add(plan, o).await.unwrap();
        assert_eq!(q.list().await.unwrap()[0].state, ItemState::AwaitingSecret);
        let item = q.list().await.unwrap()[0].id.clone();
        q.supply_secret(
            &item,
            "private",
            "key_text",
            SecretText::from_prompt(CANARY, false).unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(q.list().await.unwrap()[0].state, ItemState::Pending);
        let now = std::time::Instant::now();
        q.pump_at(now).await.unwrap();
        assert_eq!(q.list().await.unwrap()[0].state, ItemState::Pending);
        q.pump_at(now + reyin_batch::pack_run::SECRET_EXPIRY + std::time::Duration::from_secs(1))
            .await
            .unwrap();
        assert_eq!(q.list().await.unwrap()[0].state, ItemState::AwaitingSecret);
        assert_eq!(rig.dev1.printed().len() + rig.dev2.printed().len(), 0);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_paused_run_expires() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = person_queue(&rig);
        let plan = plan_keys_filed(&rig, "keys", None, Some(CANARY))
            .await
            .unwrap();
        let mut o = StartOptions::default();
        o.secret_transport_ack = true;
        let item = q.add(plan, o).await.unwrap();
        // Supply nothing more: the value is already in the plan, so the item is pending.
        q.supply_secret(
            &item,
            "private",
            "key_text",
            SecretText::from_prompt(CANARY, false).unwrap(),
        )
        .await
        .unwrap();
        q.print_all(PrintScope::All).await.unwrap();
        let run = q.runs().runs().pop().unwrap();
        run.pause().await.unwrap();
        let now = std::time::Instant::now();
        q.pump_at(now).await.unwrap();
        let later = now + reyin_batch::pack_run::SECRET_EXPIRY + std::time::Duration::from_secs(2);
        q.pump_at(later).await.unwrap();
        assert_eq!(q.list().await.unwrap()[0].state, ItemState::AwaitingSecret);
        assert!(run.state().await.is_finished());
        assert!(run.secret_records_wiped_for_tests());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_expired_secret_needs_a_new_release() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = person_queue(&rig);
        let plan = plan_keys_filed(&rig, "keys", None, Some(CANARY))
            .await
            .unwrap();
        let mut o = StartOptions::default();
        o.secret_transport_ack = true;
        let item = q.add(plan, o).await.unwrap();
        let supply = || {
            q.supply_secret(
                &item,
                "private",
                "key_text",
                SecretText::from_prompt(CANARY, false).unwrap(),
            )
        };
        supply().await.unwrap();
        q.print_all(PrintScope::All).await.unwrap();
        let run = q.runs().runs().pop().unwrap();
        run.pause().await.unwrap();
        let now = std::time::Instant::now();
        q.pump_at(now).await.unwrap();
        let later = now + reyin_batch::pack_run::SECRET_EXPIRY + std::time::Duration::from_secs(2);
        q.pump_at(later).await.unwrap();
        assert_eq!(q.list().await.unwrap()[0].state, ItemState::AwaitingSecret);
        let before = rig.dev1.printed().len() + rig.dev2.printed().len();
        // The release went with the value: a new value prints nothing by itself.
        supply().await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(q.list().await.unwrap()[0].state, ItemState::Pending);
        assert_eq!(rig.dev1.printed().len() + rig.dev2.printed().len(), before);
        // A new, confirmed release prints it.
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        // Released now (whatever the run then does): the item is no longer waiting.
        assert_ne!(q.list().await.unwrap()[0].state, ItemState::Pending);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_item_not_resumable() {
        let dir = tempfile::tempdir().unwrap();
        let id;
        {
            let rig = open(dir.path()).await;
            let q = queue(&rig);
            let members = key_members();
            let mut r =
                LabelRequest::new(rig.p1.clone(), members[0].template.clone(), "secret label");
            r.contains_secrets = true;
            let mut rec = reyin_data::Record::new();
            rec.insert("key_name".into(), "k".into());
            rec.insert("key_text".into(), CANARY.into());
            r.data = vec![rec];
            id = q.add_label(r).await.unwrap();
            rig.manager.clone().shutdown().await.ok();
        }
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        q.recover().await.unwrap();
        let l = q.list().await.unwrap();
        assert_eq!(l.len(), 1);
        assert_eq!(l[0].state, ItemState::NotResumable);
        assert!(l[0].secret);
        q.print_all(PrintScope::All).await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 0, "it does not print");
        q.remove(&id).await.unwrap();
        assert!(q.list().await.unwrap().is_empty());
    }

    // ---- values from a person or not (MD-16) -----------------------------------------------

    fn with_raw_element(doc: LabelDocument) -> LabelDocument {
        let mut v = serde_json::to_value(&doc).unwrap();
        v["elements"].as_array_mut().unwrap().push(json!({
            "type": "raw-passthrough", "id": "raw",
            "frame": {"x": 0, "y": 0, "w": 1000, "h": 1000},
            "language": "zpl", "data": "^FO0,0^FDx^FS"
        }));
        serde_json::from_value(v).unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn label_untrusted_by_default_refuses_raw() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        // Without a proof that a person typed the values, a raw printer-command element is
        // refused by core, as for any value from outside.
        let err = q
            .add_label(label(&rig.p1, with_raw_element(big()), "raw", 1))
            .await
            .unwrap_err();
        assert_eq!(
            err.code(),
            reyin_model::ErrorCode::EUnsupportedOption,
            "{err}"
        );
        assert!(rig.manager.held_jobs().await.unwrap().is_empty());
        // With the sealed proof of the editor it is the person's own label.
        let ok = label(&rig.p1, with_raw_element(big()), "raw", 1)
            .typed_by_person(reyin_batch::EditorTypedProof::for_tests());
        q.add_label(ok).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn label_without_proof_refused_on_unsafe_driver() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open_with(
            dir.path(),
            std::sync::Arc::new(UnvouchedZpl::new()),
            Vec::new(),
        )
        .await;
        let q = queue(&rig);
        let err = q
            .add_label(label(&rig.p1, big(), "plain", 1))
            .await
            .unwrap_err();
        assert_eq!(
            err.code(),
            reyin_model::ErrorCode::EUnsupportedOption,
            "{err}"
        );
        assert!(rig.manager.held_jobs().await.unwrap().is_empty());
        let ok = label(&rig.p1, big(), "typed", 1)
            .typed_by_person(reyin_batch::EditorTypedProof::for_tests());
        q.add_label(ok).await.unwrap();
    }

    // ---- one item that cannot go does not stop the others (LP-414) ----------------------------

    #[tokio::test(flavor = "multi_thread")]
    async fn unstartable_secret_item_refused_up_front() {
        // LP-K2: an empty fingerprint leaves nothing ready; the default options do not accept it.
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = person_queue(&rig);
        let plan = plan_keys_on(
            &rig,
            (&rig.p1, &rig.p2),
            file_origin(),
            "keys",
            None,
            None,
            filed_with("k", ""),
        )
        .await
        .unwrap();
        let r = q.add(plan, StartOptions::default()).await;
        assert!(
            matches!(r, Err(BatchError::InvalidSpec { field: "ready" })),
            "{r:?}"
        );
        assert!(q.list().await.unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn unstartable_secret_item_fails_alone() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = person_queue(&rig);
        let mut o = StartOptions::default();
        o.secret_transport_ack = true;
        let on = (&rig.p1, &rig.p1);
        let a = plan_keys_on(
            &rig,
            on,
            file_origin(),
            "a",
            Some("pack:dup"),
            Some(CANARY),
            filed("k"),
        )
        .await
        .unwrap();
        // The same key and plan with another secret: the start conflicts when its turn comes.
        let b = plan_keys_on(
            &rig,
            on,
            file_origin(),
            "b",
            Some("pack:dup"),
            Some("CANARY-other-0000000000000000000"),
            filed("k"),
        )
        .await
        .unwrap();
        q.add(a, o).await.unwrap();
        q.add(b, o).await.unwrap();
        q.add_label(label(&rig.p2, small(), "other-printer", 1))
            .await
            .unwrap();
        q.add_label(label(&rig.p1, big(), "behind", 1))
            .await
            .unwrap();
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        let s = states(&q).await;
        assert_eq!(s[0].1, ItemState::Completed);
        assert_eq!(s[1].1, ItemState::Failed, "only that item is blocked");
        assert_eq!(s[2].1, ItemState::Completed, "the other printer went on");
        // Printer one waits for a person (the failure pauses its group); then it goes on.
        assert_eq!(s[3].1, ItemState::Pending);
        q.resume_group(&rig.p1).await.unwrap();
        q.settle().await.unwrap();
        // The next label is another size than the key set: the roll is confirmed too.
        q.resume_group(&rig.p1).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(states(&q).await[3].1, ItemState::Completed);
    }

    // ---- every held secret expires (LP-821) ---------------------------------------------------

    fn secret_label(printer: &PrinterId, copies: u32) -> LabelRequest {
        let members = key_members();
        let mut r = LabelRequest::new(printer.clone(), members[0].template.clone(), "secret label");
        r.contains_secrets = true;
        r.options.copies = Some(copies);
        let mut rec = reyin_data::Record::new();
        rec.insert("key_name".into(), "k".into());
        rec.insert("key_text".into(), CANARY.into());
        r.data = vec![rec];
        r
    }

    fn later(from: std::time::Instant) -> std::time::Instant {
        from + reyin_batch::pack_run::SECRET_EXPIRY + std::time::Duration::from_secs(1)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_unreleased_label_expires() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        q.add_label(secret_label(&rig.p1, 1)).await.unwrap();
        let now = std::time::Instant::now();
        q.pump_at(now).await.unwrap();
        assert_eq!(q.list().await.unwrap()[0].state, ItemState::Pending);
        assert_eq!(rig.manager.held_jobs().await.unwrap().len(), 1);
        q.pump_at(later(now)).await.unwrap();
        assert_eq!(q.list().await.unwrap()[0].state, ItemState::AwaitingSecret);
        assert!(
            rig.manager.held_jobs().await.unwrap().is_empty(),
            "the held job and its secret are gone"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_paused_job_expires() {
        // Paper runs out after the first of two labels: the secret job waits paused.
        let dir = tempfile::tempdir().unwrap();
        let rig = open_faulty(dir.path(), vec![reyin_sim::Fault::PaperOutAfterLabels(1)]).await;
        let q = queue(&rig);
        q.add_label(secret_label(&rig.p1, 2)).await.unwrap();
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(q.list().await.unwrap()[0].state, ItemState::Paused);
        let now = std::time::Instant::now();
        q.pump_at(now).await.unwrap();
        assert_eq!(q.list().await.unwrap()[0].state, ItemState::Paused);
        q.pump_at(later(now)).await.unwrap();
        assert_eq!(q.list().await.unwrap()[0].state, ItemState::AwaitingSecret);
        assert_eq!(
            rig.dev1.printed().len(),
            1,
            "no second label is printed after the expiry"
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn secret_item_two_prompts_expire_from_the_first_value() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = person_queue(&rig);
        let mut o = StartOptions::default();
        o.secret_transport_ack = true;
        let item = q.add(plan_two_prompts(&rig).await, o).await.unwrap();
        let v = |s: &str| SecretText::from_prompt(s, false).unwrap();
        q.supply_secret(&item, "m", "k1", v("first-value-0001"))
            .await
            .unwrap();
        let t0 = std::time::Instant::now();
        // One prompt is still missing: the item waits, and the first value is on the clock.
        assert_eq!(q.list().await.unwrap()[0].state, ItemState::AwaitingSecret);
        q.pump_at(later(t0)).await.unwrap();
        // The second value now arrives: the first is gone, so the item still awaits.
        q.supply_secret(&item, "m", "k2", v("second-value-0002"))
            .await
            .unwrap();
        assert_eq!(q.list().await.unwrap()[0].state, ItemState::AwaitingSecret);
    }

    // ---- a printer's own media error takes the failure path (LP-415) ---------------------------

    #[tokio::test(flavor = "multi_thread")]
    async fn printer_media_error_is_failure() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open_faulty(dir.path(), vec![reyin_sim::Fault::PaperOutAfterLabels(1)]).await;
        let q = queue(&rig);
        q.add_label(label(&rig.p1, big(), "runs out", 2))
            .await
            .unwrap();
        q.add_label(label(&rig.p1, big(), "behind", 1))
            .await
            .unwrap();
        q.add_label(label(&rig.p2, small(), "other printer", 1))
            .await
            .unwrap();
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        let s = states(&q).await;
        assert_eq!(s[0].1, ItemState::Paused);
        assert_eq!(s[1].1, ItemState::Pending, "behind it on the same printer");
        assert_eq!(s[2].1, ItemState::Completed, "the other printer goes on");
        let g = q.groups().await.unwrap();
        let one = g.iter().find(|g| g.printer == rig.p1).unwrap();
        assert_eq!(one.state, GroupState::Paused(GroupPause::Error));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_item_added_after_a_release_waits_until_a_new_release() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        q.add_label(label(&rig.p1, big(), "first", 1))
            .await
            .unwrap();
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 1);
        // Added after the release: the pump goes on running, and the item stays waiting.
        q.add_label(label(&rig.p1, big(), "late", 1)).await.unwrap();
        for _ in 0..5 {
            q.pump().await.unwrap();
        }
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 1, "nothing is switched on");
        assert_eq!(states(&q).await[1], ("late".to_owned(), ItemState::Pending));
        // A group that is continued releases what waits then, once, and no later item.
        q.pause_all().await;
        q.resume_group(&rig.p1).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 2);
        q.add_label(label(&rig.p1, big(), "later", 1))
            .await
            .unwrap();
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 2, "a continue is one-shot too");
        q.print_all(PrintScope::All).await.unwrap();
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 3);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_changed_snapshot_is_refused_atomically() {
        let dir = tempfile::tempdir().unwrap();
        let rig = open(dir.path()).await;
        let q = queue(&rig);
        let a = q.add_label(label(&rig.p1, big(), "a", 1)).await.unwrap();
        // What the person was shown.
        let shown: Vec<ItemId> = q.list().await.unwrap().into_iter().map(|i| i.id).collect();
        assert_eq!(shown, std::slice::from_ref(&a));
        // An item arrives between the window and the release.
        q.add_label(label(&rig.p1, big(), "b", 1)).await.unwrap();
        let expect = shown.clone();
        let out = q
            .release_confirmed(PrintScope::All, move |items, _| {
                items.iter().map(|i| i.id.clone()).collect::<Vec<_>>() == expect
            })
            .await
            .unwrap();
        assert_eq!(out, ReleaseOutcome::Changed);
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 0, "nothing was released");
        assert!(
            states(&q)
                .await
                .iter()
                .all(|(_, s)| *s == ItemState::Pending)
        );
        // The same call with the queue as it is releases both items, once.
        let now: Vec<ItemId> = q.list().await.unwrap().into_iter().map(|i| i.id).collect();
        let out = q
            .release_confirmed(PrintScope::All, move |items, _| {
                items.iter().map(|i| i.id.clone()).collect::<Vec<_>>() == now
            })
            .await
            .unwrap();
        assert_eq!(out, ReleaseOutcome::Released);
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 2);
        // And a Continue compares the same way.
        q.add_label(label(&rig.p1, big(), "c", 1)).await.unwrap();
        q.pause_all().await;
        let out = q
            .resume_group_confirmed(&rig.p1, |items, _| items.is_empty())
            .await
            .unwrap();
        assert_eq!(out, ReleaseOutcome::Changed);
        q.settle().await.unwrap();
        assert_eq!(rig.dev1.printed().len(), 2, "the group stays held");
    }
}
