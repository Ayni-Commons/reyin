//! The in-process batch service (`reyin::batch::BatchService`) and its blocking handle, over a
//! real engine, the batch journal and the printer emulator. No hardware, no firmware.
//!
//! This file never names the local-origin types: the facade has none (see `features.rs`). The
//! test proof of a local-file plan comes from `reyin-batch`'s `test-util` feature.
#![cfg(feature = "batch")]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::field_reassign_with_default,
    missing_docs
)]

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use reyin::batch::{
    BatchError, BatchId, BatchService, BatchSpec, BatchState, MAX_ROW_PAGE, ResumeFrom,
    RetryOptions, RetryScope, RowFilter, Settings, StartMode, TemplateRef,
};
use reyin::data::{
    ColumnBinding, ColumnMapping, ColumnRef, Format, Limits, MappedRecords, SourceInfo,
    TableBuilder, ValidateOptions, map,
};
use reyin::label::LabelDocument;
use reyin::{Manager, PrinterId};
use reyin_sim::{Emulator, SimDevice, SimProvider};
use serde_json::json;

const PROFILE: &str = "zebra-zd421-203";
const SLOW_TICK: Duration = Duration::from_secs(3600);

/// The built-in asset tag on 40 mm stock without its wide barcode, as the batch tests use.
fn template() -> LabelDocument {
    let doc = reyin::templates::builtin::get("builtin:asset-tag").unwrap();
    let mut v = serde_json::to_value(&doc).unwrap();
    v["media"]["size"]["width"] = 40_000.into();
    let elements = v["elements"].as_array_mut().unwrap();
    elements.retain(|e| e["id"] != "asset-barcode");
    for e in elements {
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
    serde_json::from_value(v).unwrap()
}

/// The same template with a raw printer-language element: only a person-started batch may
/// print it, so an unattended plan must be blocked.
fn raw_template() -> LabelDocument {
    let mut v = serde_json::to_value(template()).unwrap();
    v["elements"].as_array_mut().unwrap().push(json!({
        "type": "raw-passthrough", "id": "raw-1", "language": "zpl", "data": "^XA^XZ",
        "frame": {"x": 0, "y": 0, "w": 1000, "h": 1000}
    }));
    serde_json::from_value(v).unwrap()
}

fn records(doc: &LabelDocument, owners: &[&str]) -> MappedRecords {
    records_from(doc, owners, SourceInfo::new(Format::Json))
}

fn records_from(doc: &LabelDocument, owners: &[&str], source: SourceInfo) -> MappedRecords {
    let mut b = TableBuilder::new(source, Limits::default());
    b.headers(["asset_id", "owner"]).unwrap();
    for (i, owner) in owners.iter().enumerate() {
        b.push_text_row(
            i as u64 + 2,
            ["NB-2026-014".to_owned(), (*owner).to_owned()],
        )
        .unwrap();
    }
    let mapping = ColumnMapping::new(
        doc.variables
            .iter()
            .map(|v| ColumnBinding::new(v.key.clone(), ColumnRef::ByHeader(v.key.clone())))
            .collect(),
    );
    let mut o = ValidateOptions::default();
    o.untrusted = true;
    map(&b.finish(), &mapping, &doc.variables, &o).unwrap()
}

fn spec(doc: LabelDocument, printer: &PrinterId, owners: &[&str]) -> BatchSpec {
    let recs = records(&doc, owners);
    let mut s = BatchSpec::new(TemplateRef::Document(Box::new(doc)), recs, printer.clone());
    s.header_confirmed = true;
    s.title = "service test".to_owned();
    s
}

fn owners(n: usize) -> Vec<String> {
    (1..=n).map(|i| format!("owner {i}")).collect()
}

fn refs(v: &[String]) -> Vec<&str> {
    v.iter().map(String::as_str).collect()
}

/// A sim printer and an engine over it.
struct Rig {
    dir: tempfile::TempDir,
    device: SimDevice,
    provider: SimProvider,
    address: reyin::transport::DeviceAddress,
}

impl Rig {
    fn new(device: SimDevice) -> Self {
        let provider = SimProvider::new();
        provider.add(device.clone());
        let address = reyin::transport::DeviceAddress {
            kind: reyin::transport::TransportKind::Sim,
            address: device.address(),
        };
        Self {
            dir: tempfile::tempdir().unwrap(),
            device,
            provider,
            address,
        }
    }

    fn builder(&self, dir: &Path) -> reyin::ManagerBuilder {
        Manager::builder()
            .data_dir(dir)
            .driver(Arc::new(reyin_driver_zpl::ZplDriver))
            .transport(Arc::new(self.provider.clone()))
            .poll_intervals(Duration::from_millis(40), Duration::from_millis(40))
    }

    async fn engine(&self) -> (Manager, PrinterId) {
        let manager = self.builder(self.dir.path()).build().await.unwrap();
        let info = manager
            .add_manual(self.address.clone(), PROFILE)
            .await
            .unwrap();
        (manager, info.id)
    }
}

fn zpl_device() -> SimDevice {
    SimDevice::new(Emulator::Zpl, PROFILE, "svc")
}

/// Poll until `f` holds for the batch's state. The simulator's print clock is virtual, so a
/// device given with a print speed prints only when this lets its time pass.
async fn wait_for(
    svc: &BatchService,
    dev: Option<&SimDevice>,
    id: &BatchId,
    what: &str,
    f: impl Fn(BatchState) -> bool,
) {
    let end = Instant::now() + Duration::from_secs(8);
    loop {
        let st = svc.status(id).await.unwrap().state;
        if f(st) {
            return;
        }
        assert!(
            Instant::now() < end,
            "{what}: stuck in {st:?} {:?}",
            svc.status(id).await.unwrap().record
        );
        if let Some(dev) = dev {
            dev.advance_time(Duration::from_secs(1));
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Lets a sim printer's virtual clock run in the background while a test calls the service.
struct Clock(tokio::task::JoinHandle<()>);

impl Clock {
    fn run(dev: &SimDevice) -> Self {
        let dev = dev.clone();
        Self(tokio::spawn(async move {
            loop {
                dev.advance_time(Duration::from_millis(500));
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }))
    }
}

impl Drop for Clock {
    fn drop(&mut self) {
        self.0.abort();
    }
}

mod batch {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn service_plan_start_complete_on_sim() {
        let rig = Rig::new(zpl_device());
        let (manager, printer) = rig.engine().await;
        let mut settings = Settings::default();
        settings.tick = Duration::from_millis(20);
        let svc = BatchService::start(manager, settings).await.unwrap();
        let o = owners(3);
        let plan = svc
            .plan(spec(template(), &printer, &refs(&o)))
            .await
            .unwrap();
        assert!(plan.preview().startable);
        let started = svc
            .start_plan(plan, "svc:complete", StartMode::Immediate)
            .await
            .unwrap();
        assert!(started.created);
        wait_for(&svc, None, &started.id, "complete", BatchState::is_finished).await;
        let status = svc.status(&started.id).await.unwrap();
        assert_eq!(status.state, BatchState::Completed);
        assert_eq!(status.record.counts.printed, 3);
        assert_eq!(rig.device.printed().len(), 3);
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn start_with_same_key_returns_the_existing_batch() {
        let rig = Rig::new(zpl_device());
        let (manager, printer) = rig.engine().await;
        let mut settings = Settings::default();
        settings.tick = Duration::from_millis(20);
        let svc = BatchService::start(manager, settings).await.unwrap();
        let o = owners(2);
        let plan = |o: &[&str]| spec(template(), &printer, o);
        let first = svc
            .start_plan(
                svc.plan(plan(&refs(&o))).await.unwrap(),
                "svc:same-key",
                StartMode::Immediate,
            )
            .await
            .unwrap();
        assert_eq!(
            svc.key_lookups(),
            0,
            "a start under the cap makes no lookup before it creates"
        );
        let second = svc
            .start_plan(
                svc.plan(plan(&refs(&o))).await.unwrap(),
                "svc:same-key",
                StartMode::Immediate,
            )
            .await
            .unwrap();
        assert!(first.created && !second.created);
        assert_eq!(first.id, second.id);
        // The same key with another plan is a conflict, not a second batch.
        let other = svc.plan(plan(&["someone else"])).await.unwrap();
        let err = svc
            .start_plan(other, "svc:same-key", StartMode::Immediate)
            .await
            .unwrap_err();
        assert!(matches!(err, BatchError::IdempotencyConflict), "{err:?}");
        wait_for(&svc, None, &first.id, "complete", BatchState::is_finished).await;
        assert_eq!(rig.device.printed().len(), 2, "printed once");
        assert_eq!(
            svc.status(&first.id).await.unwrap().record.counts.printed,
            2
        );
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn rows_paging_stays_within_cap() {
        let rig = Rig::new(zpl_device());
        let (manager, printer) = rig.engine().await;
        let mut settings = Settings::default();
        settings.tick = SLOW_TICK;
        let svc = BatchService::start(manager, settings).await.unwrap();
        let o = owners(5);
        let plan = svc
            .plan(spec(template(), &printer, &refs(&o)))
            .await
            .unwrap();
        let started = svc
            .start_plan(plan, "svc:paging", StartMode::Pending)
            .await
            .unwrap();
        for limit in [0, MAX_ROW_PAGE + 1, u32::MAX] {
            let mut f = RowFilter::default();
            f.limit = limit;
            let err = svc.rows(&started.id, f).await.unwrap_err();
            assert!(
                matches!(err, BatchError::InvalidSpec { field: "limit" }),
                "limit {limit}: {err:?}"
            );
        }
        let mut seen = Vec::new();
        let mut from = None;
        loop {
            let mut f = RowFilter::default();
            f.limit = 2;
            f.from_row = from;
            let page = svc.rows(&started.id, f).await.unwrap();
            assert!(page.len() <= 2);
            let Some(last) = page.last() else { break };
            from = Some(last.row_no + 1);
            seen.extend(page.iter().map(|r| r.row_no));
        }
        assert_eq!(seen.len(), 5, "every row once: {seen:?}");
        let mut sorted = seen.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted, seen, "pages do not overlap");
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pause_resume_cancel_release() {
        let rig = Rig::new(zpl_device().with_print_speed(2));
        let (manager, printer) = rig.engine().await;
        let mut settings = Settings::default();
        settings.tick = Duration::from_millis(20);
        let svc = BatchService::start(manager, settings).await.unwrap();
        let o = owners(4);
        let mk = |key: &'static str, mode: StartMode| {
            let (svc, printer, o) = (&svc, &printer, &o);
            async move {
                let mut sp = spec(template(), printer, &refs(o));
                sp.chunk_size = 2;
                let plan = svc.plan(sp).await.unwrap();
                svc.start_plan(plan, key, mode).await.unwrap()
            }
        };
        let mut events = svc.events().unwrap();
        // A pending batch prints nothing until it is released.
        let a = mk("svc:ctl-a", StartMode::Pending).await;
        assert_eq!(a.state, BatchState::Pending);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(rig.device.printed().len(), 0);
        let released = svc.release(&a.id).await.unwrap();
        assert_eq!(released.state, BatchState::Running);
        // A running batch pauses, stays paused, and resumes.
        let paused = svc.pause(&a.id).await.unwrap();
        assert_eq!(paused.state, BatchState::Paused);
        assert!(paused.seq > released.seq, "each change moves the counter");
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(svc.status(&a.id).await.unwrap().state, BatchState::Paused);
        let resumed = svc.resume(&a.id).await.unwrap();
        assert_eq!(resumed.state, BatchState::Running);
        // A batch that is not finished cannot be deleted; a canceled one can.
        let b = mk("svc:ctl-b", StartMode::Pending).await;
        let canceled = svc.cancel(&b.id).await.unwrap();
        assert!(matches!(
            canceled.state,
            BatchState::Canceled | BatchState::Canceling
        ));
        wait_for(&svc, None, &b.id, "canceled", |s| s == BatchState::Canceled).await;
        svc.delete(&b.id).await.unwrap();
        assert!(svc.status(&b.id).await.is_err(), "deleted with its rows");
        wait_for(
            &svc,
            Some(&rig.device),
            &a.id,
            "a finishes",
            BatchState::is_finished,
        )
        .await;
        assert_eq!(rig.device.printed().len(), 4);
        // The changes reached the subscriber, in order, as identifiers and counts.
        let mut last = 0;
        let mut seen = 0;
        while let Some(e) = events.try_recv() {
            if e.batch == a.id {
                assert!(e.seq > last);
                last = e.seq;
                seen += 1;
            }
        }
        assert!(seen >= 3, "{seen}");
        svc.shutdown().await;
    }

    /// A slow printer and a started batch of three rows in one chunk, then the process
    /// "dies" (the engine stops with no service shutdown): returns the rig and the batch.
    async fn crash_midway(settings: &Settings) -> (Rig, BatchId) {
        let rig = Rig::new(zpl_device().with_print_speed(2));
        let (manager, printer) = rig.engine().await;
        let svc = BatchService::start(manager.clone(), settings.clone())
            .await
            .unwrap();
        let o = owners(3);
        let mut sp = spec(template(), &printer, &refs(&o));
        sp.chunk_size = 3;
        let plan = svc.plan(sp).await.unwrap();
        let started = svc
            .start_plan(plan, "svc:crash", StartMode::Immediate)
            .await
            .unwrap();
        // Until a label of the chunk was written and journalled: only then is the outcome
        // of the in-flight labels doubtful to the next engine (before that, its doubtful
        // range is empty).
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let jobs = manager.jobs(reyin::JobFilter::default()).await.unwrap();
            if jobs.iter().any(|j| j.labels_sent >= 1) {
                break;
            }
            assert!(Instant::now() < end, "no label was written");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        drop(svc);
        manager.shutdown().await.unwrap();
        (rig, started.id)
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn restart_comes_back_paused_not_resumed() {
        // The caller even asks for `auto_resume`: the service ignores it.
        let mut settings = Settings::default();
        settings.tick = Duration::from_millis(20);
        settings.config.auto_resume = true;
        let (rig, id) = crash_midway(&settings).await;
        let before = rig.device.printed().len();
        let manager = rig.builder(rig.dir.path()).build().await.unwrap();
        let svc = BatchService::start(manager, settings).await.unwrap();
        assert_eq!(svc.recovery().loaded, 1);
        assert!(!svc.config().auto_resume);
        tokio::time::sleep(Duration::from_millis(500)).await;
        let st = svc.status(&id).await.unwrap();
        assert_eq!(st.state, BatchState::Paused, "{:?}", st.record);
        assert_eq!(
            rig.device.printed().len(),
            before,
            "nothing printed by itself"
        );
        // Only a person moves it on, and a doubtful label still waits for a person's choice.
        svc.resume(&id).await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(svc.status(&id).await.unwrap().state, BatchState::Paused);
        assert_eq!(rig.device.printed().len(), before, "nothing was sent again");
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn retry_failed_and_resolve_interrupted_with_a_sim_fault() {
        let mut settings = Settings::default();
        settings.tick = Duration::from_millis(20);
        let (rig, id) = crash_midway(&settings).await;
        let manager = rig.builder(rig.dir.path()).build().await.unwrap();
        let svc = BatchService::start(manager, settings).await.unwrap();
        let st = svc.status(&id).await.unwrap();
        assert_eq!(st.state, BatchState::Paused);
        // A person resumes (a restart resolves nothing by itself): the engine reconciles the
        // job, which then waits for the person's choice. Then the person skips the doubtful
        // labels: nothing is sent again and they stay doubtful.
        svc.resume(&id).await.unwrap();
        let _clock = Clock::run(&rig.device);
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            match svc.resolve_interrupted(&id, ResumeFrom::Skip).await {
                Ok(_) => break,
                Err(e) => assert!(
                    Instant::now() < end,
                    "no job came to wait for a person: {e:?}"
                ),
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // A retry is refused while the batch is not finished.
        if !svc.status(&id).await.unwrap().state.is_finished() {
            let err = svc.retry(&id, RetryOptions::default()).await.unwrap_err();
            assert!(matches!(err, BatchError::InvalidState { .. }), "{err:?}");
        }
        wait_for(&svc, None, &id, "skip", BatchState::is_finished).await;
        let done = svc.status(&id).await.unwrap();
        assert_eq!(done.state, BatchState::CompletedWithFailures);
        let doubtful = done.record.counts.interrupted;
        assert!(doubtful > 0);
        // Asking for the doubtful rows sends them again (a label can print twice).
        let (report, _) = svc
            .retry(
                &id,
                RetryOptions::with_scope(RetryScope::FailedAndInterrupted),
            )
            .await
            .unwrap();
        assert_eq!(report.retried, doubtful);
        wait_for(&svc, None, &id, "retry", BatchState::is_finished).await;
        let end = svc.status(&id).await.unwrap();
        assert_eq!(end.state, BatchState::Completed);
        assert_eq!(end.record.counts.interrupted, 0);
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn default_plan_is_unattended() {
        let rig = Rig::new(zpl_device());
        let (manager, printer) = rig.engine().await;
        let svc = BatchService::start(manager, Settings::default())
            .await
            .unwrap();
        // A raw printer-language element prints only for a person: an unattended plan is
        // blocked, and the service refuses to start it.
        let o = owners(2);
        let plan = svc
            .plan(spec(raw_template(), &printer, &refs(&o)))
            .await
            .unwrap();
        let preview = plan.preview();
        assert!(
            preview.untrusted_values,
            "values of an unattended plan are untrusted"
        );
        assert!(!preview.origin.is_local_file() && !preview.origin.is_editor_typed());
        assert!(!preview.startable);
        assert!(
            preview
                .blocking
                .iter()
                .any(|b| b.slug == reyin::batch::SLUG_RAW_ELEMENT_IN_UNTRUSTED_BATCH),
            "{:?}",
            preview.blocking
        );
        assert!(
            svc.start_plan(plan, "svc:raw", StartMode::Immediate)
                .await
                .is_err()
        );
        assert!(svc.list().await.unwrap().is_empty(), "no batch was created");
        assert_eq!(rig.device.printed().len(), 0);
        // The same template without the raw element is fine.
        let ok = svc
            .plan(spec(template(), &printer, &refs(&o)))
            .await
            .unwrap();
        assert!(ok.preview().startable);
        // The default host is unattended, so it starts a plan that agrees with it.
        let started = svc
            .start_plan(ok, "svc:unattended", StartMode::Pending)
            .await
            .unwrap();
        assert!(started.created);
        svc.shutdown().await;
    }

    /// One person-start authorizes one batch start: the hook that applies it runs once per
    /// call that passes the cap check (also for a key that already names a batch: the start
    /// is spent and nothing new starts) and never when the cap refuses first.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_person_start_hook_runs_once_per_call_that_passes_the_cap() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let rig = Rig::new(zpl_device());
        let (manager, printer) = rig.engine().await;
        let svc = BatchService::start(manager, Settings::default())
            .await
            .unwrap();
        let calls = Arc::new(AtomicU32::new(0));
        let hook = |calls: &Arc<AtomicU32>| {
            let calls = Arc::clone(calls);
            move |h| {
                calls.fetch_add(1, Ordering::SeqCst);
                h
            }
        };
        let o = owners(1);
        let first = svc
            .start_plan_with(
                svc.plan(spec(template(), &printer, &refs(&o)))
                    .await
                    .unwrap(),
                "svc:hook",
                StartMode::Pending,
                hook(&calls),
            )
            .await
            .unwrap();
        assert!(first.created);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let again = svc
            .start_plan_with(
                svc.plan(spec(template(), &printer, &refs(&o)))
                    .await
                    .unwrap(),
                "svc:hook",
                StartMode::Pending,
                hook(&calls),
            )
            .await
            .unwrap();
        assert!(!again.created);
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "the hook runs before the journal says the batch exists"
        );
        let conflict = svc
            .start_plan_with(
                svc.plan(spec(template(), &printer, &["other"]))
                    .await
                    .unwrap(),
                "svc:hook",
                StartMode::Pending,
                hook(&calls),
            )
            .await;
        assert!(conflict.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 3, "one call, one spent start");
        // A retry runs on a host rebuilt unattended: it never calls the person's hook.
        svc.release(&first.id).await.unwrap();
        wait_for(&svc, None, &first.id, "done", BatchState::is_finished).await;
        let _ = svc.retry(&first.id, RetryOptions::default()).await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            3,
            "a retry is not a person's start"
        );
        svc.shutdown().await;
    }

    /// A plan read from a local file needs a person's host: started with the default host it
    /// is refused before the journal is touched, so no batch exists afterwards. (The host of
    /// a person's start cannot be built here, so the other pairs are in the unit test.)
    #[tokio::test(flavor = "multi_thread")]
    async fn a_person_plan_with_the_default_host_is_refused_before_the_journal() {
        let rig = Rig::new(zpl_device());
        let (manager, printer) = rig.engine().await;
        let svc = BatchService::start(manager, Settings::default())
            .await
            .unwrap();
        let o = owners(2);
        let doc = template();
        let mut source = SourceInfo::new(Format::Json);
        source.byte_len = 64;
        source.name = Some("owners.json".to_owned());
        let mut sp = spec(doc.clone(), &printer, &refs(&o));
        sp.records = records_from(&doc, &refs(&o), source);
        let plan = svc
            .plan_with_origin(
                sp,
                reyin::batch::PlanOrigin::local_file(reyin::batch::LocalFileProof::for_tests()),
                &reyin::data::Budget::default(),
            )
            .await
            .unwrap();
        assert!(plan.preview().origin.is_local_file());
        let lookups = svc.key_lookups();
        let refused = svc
            .start_plan(plan, "svc:origin", StartMode::Immediate)
            .await;
        assert!(
            matches!(refused, Err(BatchError::InvalidSpec { field: "origin" })),
            "{refused:?}"
        );
        assert!(
            svc.list().await.unwrap().is_empty(),
            "no batch is journalled"
        );
        assert_eq!(svc.key_lookups(), lookups, "no lookup either");
        assert_eq!(rig.device.printed().len(), 0);
        svc.shutdown().await;
    }

    /// The cap is checked before the hook runs: a refused start spends nothing.
    #[tokio::test(flavor = "multi_thread")]
    async fn the_hook_does_not_run_when_the_cap_refuses_first() {
        use std::sync::atomic::{AtomicU32, Ordering};
        let rig = Rig::new(zpl_device());
        let (manager, printer) = rig.engine().await;
        let mut settings = Settings::default();
        settings.config.max_active_batches = 1;
        let svc = BatchService::start(manager, settings).await.unwrap();
        let o = owners(1);
        let first = svc
            .plan(spec(template(), &printer, &refs(&o)))
            .await
            .unwrap();
        svc.start_plan(first, "svc:cap:1", StartMode::Pending)
            .await
            .unwrap();
        let calls = Arc::new(AtomicU32::new(0));
        let seen = Arc::clone(&calls);
        let second = svc
            .plan(spec(template(), &printer, &refs(&o)))
            .await
            .unwrap();
        let refused = svc
            .start_plan_with(second, "svc:cap:2", StartMode::Pending, move |h| {
                seen.fetch_add(1, Ordering::SeqCst);
                h
            })
            .await;
        assert!(matches!(refused, Err(reyin::batch::BatchError::Busy)));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        svc.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn events_are_bounded_and_never_block_the_loop() {
        let rig = Rig::new(zpl_device());
        let (manager, printer) = rig.engine().await;
        let mut settings = Settings::default();
        settings.tick = Duration::from_millis(5);
        settings.event_queue = 4;
        let svc = BatchService::start(manager, settings).await.unwrap();
        let mut idle = svc.events().unwrap();
        let mut listener = svc.events().unwrap();
        // Many one-row chunks make many changes; `idle` is never read.
        let o = owners(150);
        let mut sp = spec(template(), &printer, &refs(&o));
        sp.chunk_size = 1;
        let plan = svc.plan(sp).await.unwrap();
        let started = svc
            .start_plan(plan, "svc:events", StartMode::Immediate)
            .await
            .unwrap();
        let mut heard = 0_usize;
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            while listener.try_recv().is_some() {
                heard += 1;
            }
            if svc.status(&started.id).await.unwrap().state.is_finished() {
                break;
            }
            assert!(
                Instant::now() < end,
                "the loop stopped: a subscriber blocked it: {:?}",
                svc.status(&started.id).await.unwrap().record.counts
            );
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
        // The journal shows the end before the loop has published its last change. Shutdown
        // joins the loop, refreshes every batch one last time and closes the stream: after
        // it nothing more can arrive, so draining to the end of each stream is exact.
        svc.shutdown().await;
        while listener.recv().await.is_some() {
            heard += 1;
        }
        let mut queued = 0_usize;
        while idle.recv().await.is_some() {
            queued += 1;
        }
        assert!(heard > 0);
        assert!(queued <= 4, "the queue is bounded: {queued}");
        assert!(idle.lost() > 0, "the unread stream lost events");
        assert!(queued + idle.lost() as usize >= heard.min(5));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn shutdown_pauses_running_and_joins() {
        let rig = Rig::new(zpl_device().with_print_speed(1));
        let (manager, printer) = rig.engine().await;
        let mut settings = Settings::default();
        settings.tick = Duration::from_millis(20);
        let svc = BatchService::start(manager, settings).await.unwrap();
        let o = owners(3);
        let plan = svc
            .plan(spec(template(), &printer, &refs(&o)))
            .await
            .unwrap();
        let started = svc
            .start_plan(plan, "svc:down", StartMode::Immediate)
            .await
            .unwrap();
        wait_for(&svc, None, &started.id, "running", |s| {
            s == BatchState::Running
        })
        .await;
        svc.shutdown().await;
        assert_eq!(
            svc.status(&started.id).await.unwrap().state,
            BatchState::Paused
        );
        svc.shutdown().await; // idempotent
        let plan = svc
            .plan(spec(template(), &printer, &refs(&o)))
            .await
            .unwrap();
        assert!(
            svc.start_plan(plan, "svc:after", StartMode::Immediate)
                .await
                .is_err(),
            "a stopped service starts nothing"
        );
        assert!(svc.resume(&started.id).await.is_err());
        assert!(svc.events().is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_tick_below_the_minimum_is_refused() {
        let rig = Rig::new(zpl_device());
        let (manager, _) = rig.engine().await;
        let mut settings = Settings::default();
        settings.tick = Duration::ZERO;
        let err = BatchService::start(manager, settings).await.unwrap_err();
        assert!(matches!(err, BatchError::InvalidSpec { field: "tick" }));
    }
}

#[cfg(feature = "blocking")]
mod blocking {
    use super::*;
    use reyin::ErrorCode;
    use reyin::blocking::Manager as BlockingManager;

    fn open(rig: &Rig) -> (BlockingManager, PrinterId) {
        let m = BlockingManager::from_builder(rig.builder(rig.dir.path())).unwrap();
        let printer = m.add_manual(rig.address.clone(), PROFILE).unwrap().id;
        (m, printer)
    }

    fn settings() -> Settings {
        let mut s = Settings::default();
        s.tick = Duration::from_millis(20);
        s
    }

    fn finish(svc: &reyin::blocking::BlockingBatchService, id: &BatchId) -> BatchState {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let st = svc.status(id).unwrap().state;
            if st.is_finished() || Instant::now() > end {
                return st;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn batch_roundtrip() {
        let rig = Rig::new(zpl_device());
        let (m, printer) = open(&rig);
        let svc = m.batch_service(settings()).unwrap();
        let events = svc.events().unwrap();
        let o = owners(3);
        let plan = svc.plan(spec(template(), &printer, &refs(&o))).unwrap();
        assert!(plan.preview().startable);
        let started = svc
            .start_plan(plan, "blk:round", StartMode::Immediate)
            .unwrap();
        assert!(started.created);
        assert_eq!(finish(&svc, &started.id), BatchState::Completed);
        let status = svc.status(&started.id).unwrap();
        assert_eq!(status.record.counts.printed, 3);
        assert_eq!(rig.device.printed().len(), 3);
        // The same key finds the batch; the rows page; the batch deletes once finished.
        let again = svc
            .start_plan(
                svc.plan(spec(template(), &printer, &refs(&o))).unwrap(),
                "blk:round",
                StartMode::Immediate,
            )
            .unwrap();
        assert!(!again.created);
        let mut f = RowFilter::default();
        f.limit = 2;
        assert_eq!(svc.rows(&started.id, f).unwrap().len(), 2);
        let mut f = RowFilter::default();
        f.limit = MAX_ROW_PAGE + 1;
        assert!(svc.rows(&started.id, f).is_err());
        assert!(events.recv_timeout(Duration::from_secs(5)).is_ok());
        svc.delete(&started.id).unwrap();
        assert!(svc.list().unwrap().is_empty());
        svc.shutdown().unwrap();
        svc.shutdown().unwrap(); // idempotent
        m.shutdown().unwrap();
    }

    #[test]
    fn batch_controls_run_on_the_worker() {
        let rig = Rig::new(zpl_device().with_print_speed(1));
        let (m, printer) = open(&rig);
        let svc = m.batch_service(settings()).unwrap();
        let o = owners(2);
        let plan = svc.plan(spec(template(), &printer, &refs(&o))).unwrap();
        let started = svc.start_plan(plan, "blk:ctl", StartMode::Pending).unwrap();
        assert_eq!(started.state, BatchState::Pending);
        assert_eq!(svc.release(&started.id).unwrap().state, BatchState::Running);
        assert_eq!(svc.pause(&started.id).unwrap().state, BatchState::Paused);
        assert_eq!(svc.resume(&started.id).unwrap().state, BatchState::Running);
        assert!(matches!(
            svc.cancel(&started.id).unwrap().state,
            BatchState::Canceled | BatchState::Canceling
        ));
        drop(svc);
        m.shutdown().unwrap();
    }

    /// A caller already on a runtime thread must not deadlock: the work runs on the owned
    /// worker, and the call returns an answer.
    #[tokio::test(flavor = "current_thread")]
    async fn batch_call_from_a_runtime_thread_does_not_deadlock() {
        let rig = Rig::new(zpl_device());
        let (m, printer) = open(&rig);
        let svc = m.batch_service(settings()).unwrap();
        assert!(svc.list().unwrap().is_empty());
        let o = owners(1);
        let plan = svc.plan(spec(template(), &printer, &refs(&o))).unwrap();
        let started = svc.start_plan(plan, "blk:rt", StartMode::Pending).unwrap();
        assert_eq!(svc.list().unwrap().len(), 1);
        assert_eq!(svc.status(&started.id).unwrap().state, BatchState::Pending);
        drop(svc);
        m.shutdown().unwrap();
    }

    #[test]
    fn batch_second_service_on_a_locked_data_dir_is_a_typed_error() {
        let rig = Rig::new(zpl_device());
        let (m, _printer) = open(&rig);
        // Another manager (a daemon, or a second process) holds the directory: a typed
        // error that names it, not a hang.
        let start = Instant::now();
        let err = BlockingManager::from_builder(rig.builder(rig.dir.path()))
            .err()
            .expect("the data directory is locked");
        assert!(start.elapsed() < Duration::from_secs(30));
        assert!(err.message.contains("daemon"), "{}", err.message);
        // One service at a time per manager.
        let svc = m.batch_service(settings()).unwrap();
        let err = m.batch_service(settings()).err().unwrap();
        assert_eq!(err.code, ErrorCode::EBatchState);
        drop(svc);
        let again = m.batch_service(settings()).unwrap();
        drop(again);
        m.shutdown().unwrap();
    }

    #[test]
    fn batch_service_drop_joins_the_worker() {
        let rig = Rig::new(zpl_device().with_print_speed(1));
        let (m, printer) = open(&rig);
        let svc = m.batch_service(settings()).unwrap();
        let o = owners(3);
        let plan = svc.plan(spec(template(), &printer, &refs(&o))).unwrap();
        let started = svc
            .start_plan(plan, "blk:drop", StartMode::Immediate)
            .unwrap();
        assert_eq!(started.state, BatchState::Running);
        // Dropping the handle shuts the service down on the worker: the batch is left
        // paused, and nothing keeps running behind the caller.
        drop(svc);
        let svc = m.batch_service(settings()).unwrap();
        assert_eq!(svc.recovery().loaded, 1, "the paused batch is found again");
        assert_eq!(svc.status(&started.id).unwrap().state, BatchState::Paused);
        drop(svc);
        // The worker joins when the manager stops; a call afterwards is refused, not hung.
        m.shutdown().unwrap();
        assert!(m.printers().is_err());
    }
}
