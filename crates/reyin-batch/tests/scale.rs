//! Scale and soak tests of the batch engine (BAT-20, BAT-34, V-F1-11).
//!
//! Every test here is `#[ignore]`d: the normal run stays fast. Run them one process at a
//! time, in release or debug, with the counting allocator reading the whole process:
//!
//! ```text
//! cargo test -p reyin-batch --all-features --test scale -- --ignored --test-threads=1 --nocapture
//! ```
//!
//! * `hundred_thousand_rows` plans and runs 100,000 rows, 1,000,000 labels, through the
//!   in-memory doubles and asserts the peak heap stays under the 512 MiB ceiling.
//! * `core_journal_hundred_thousand_rows` plans 100,000 rows against a real core `Manager`,
//!   writes the batch to the journal and spool, and recovers it after a restart, under the
//!   same ceiling.
//! * `soak_many_batches_does_not_grow` and `soak_restarts_do_not_leak` look for growth of
//!   heap, tasks and open files over many batches and many restarts.
//!
//! The peak is the largest number of live heap bytes the process held at any time since the
//! last reset, input records included (`reyin-alloc-probe`, a counting global allocator). It
//! is a heap figure, not the resident set size; the crate documentation lists the resident
//! figure measured with `/usr/bin/time -l` next to it.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::await_holding_lock,
    missing_docs
)]

use std::collections::BTreeMap;
use std::future::Future;
use std::path::Path;
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use reyin_alloc_probe::CountingAlloc;
use reyin_batch::testing::{Failpoints, MemStore, SimCore};
use reyin_batch::{
    BatchConfig, BatchId, BatchPlan, BatchSpec, BatchState, CorePlanHost, CoreRunnerHost,
    CoreStore, PlanHost, PlanOrigin, RowState, Runner, RunnerSetup, TemplateRef, plan_batch,
};
use reyin_core::Manager;
use reyin_data::{
    Budget, ColumnBinding, ColumnMapping, ColumnRef, Format, Limits, MappedRecords, SourceInfo,
    TableBuilder, ValidateOptions, map,
};
use reyin_model::Error;
use reyin_model::driver::Driver;
use reyin_model::ids::PrinterId;
use reyin_model::label::{LabelDocument, VariableDecl, VariableKind};
use reyin_model::options::PrintOptions;
use reyin_sim::{Emulator, SimDevice, SimProvider};
use reyin_templates::Engine;
use serde_json::{Value, json};

#[global_allocator]
static ALLOC: CountingAlloc = CountingAlloc;

/// The peak memory ceiling of a 100,000-row plan (specification, limits table).
const CEILING: usize = 512 * 1024 * 1024;
const MIB: f64 = 1024.0 * 1024.0;
const PROFILE_ZPL: &str = "zebra-zd421-203";

/// The counters are process wide: one test at a time.
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

fn mib(bytes: usize) -> f64 {
    bytes as f64 / MIB
}

fn block_on<F: Future>(f: F) -> F::Output {
    let mut f = pin!(f);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
    }
}

/// Open file descriptors of this process, where the platform lists them.
fn open_fds() -> Option<usize> {
    ["/proc/self/fd", "/dev/fd"]
        .iter()
        .find_map(|p| std::fs::read_dir(p).ok())
        .map(|d| d.count())
}

fn alive_tasks() -> usize {
    tokio::runtime::Handle::current()
        .metrics()
        .num_alive_tasks()
}

// ---- in-memory plan input ---------------------------------------------------------------

fn text_template() -> LabelDocument {
    let mut base: Value = serde_json::from_str(include_str!(
        "../../reyin-templates/templates/samples/hello.json"
    ))
    .unwrap();
    base["variables"] = json!([
        {"key": "name", "kind": {"type": "text", "maxLen": 40}, "label": "n", "required": false},
    ]);
    base["elements"] = json!([{
        "type": "text", "id": "greeting",
        "frame": {"x": 0, "y": 0, "w": 40000, "h": 10000},
        "text": "Hello, {{name}}!", "sizePt": 12, "weight": 400
    }]);
    serde_json::from_value(base).unwrap()
}

fn text_records(n: usize) -> MappedRecords {
    let mut b = TableBuilder::new(SourceInfo::new(Format::Csv), Limits::default());
    b.headers(["name"]).unwrap();
    for i in 0..n {
        b.push_text_row(i as u64 + 2, [format!("row{}", i + 1)])
            .unwrap();
    }
    let decl = VariableDecl {
        key: "name".into(),
        kind: VariableKind::Text { max_len: Some(40) },
        label: "n".into(),
        required: false,
        default: None,
    };
    let mapping = ColumnMapping::new(vec![ColumnBinding::new(
        "name",
        ColumnRef::ByHeader("name".into()),
    )]);
    let mut o = ValidateOptions::default();
    o.untrusted = true;
    map(&b.finish(), &mapping, &[decl], &o).unwrap()
}

/// A plan host that knows no printer: every preflight passes.
struct Quiet;

impl PlanHost for Quiet {
    async fn automation_safe(&self, _: &PrinterId) -> Result<bool, Error> {
        Ok(true)
    }
    async fn peek_counters(&self, _: &str) -> Result<BTreeMap<String, i64>, Error> {
        Ok(BTreeMap::new())
    }
    async fn preflight_label(
        &self,
        _: &PrinterId,
        _: &LabelDocument,
        _: &LabelDocument,
        _: &PrintOptions,
    ) -> Result<(), Error> {
        Ok(())
    }
}

fn quiet_plan(rows: usize, copies: u32) -> BatchPlan {
    let mut spec = BatchSpec::new(
        TemplateRef::Document(Box::new(text_template())),
        text_records(rows),
        PrinterId("p".into()),
    );
    spec.copies = copies;
    spec.render_time = Some(time::OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap());
    block_on(plan_batch(
        &Quiet,
        &Engine::new(),
        spec,
        &BatchConfig::default(),
        PlanOrigin::unattended(),
        &Budget::default(),
    ))
    .unwrap()
}

/// Run a plan to its end on the in-memory doubles; returns the labels printed.
fn run_plan(plan: &BatchPlan) -> (usize, BatchState) {
    let fp = Failpoints::new();
    let core = SimCore::new(fp.clone(), 1);
    let store = MemStore::new(fp, BatchState::Running, plan.chunks());
    let setup = RunnerSetup::from_plan(BatchId::new(), plan, &BatchConfig::default());
    let mut r = Runner::new(
        store,
        core.clone(),
        setup,
        plan.chunks().to_vec(),
        BatchState::Running,
    )
    .unwrap();
    for _ in 0..10_000_000 {
        block_on(r.drive()).unwrap();
        if r.is_finished() {
            break;
        }
        core.advance(1_000);
    }
    assert!(r.is_finished(), "{:?}", r.state());
    assert!(r.rows().all(|(_, s)| s == RowState::Printed));
    (core.printed().len(), r.state())
}

// ---- scale ------------------------------------------------------------------------------

/// BAT-20, BAT-34, V-F1-11: 100,000 rows and 1,000,000 labels within 512 MiB.
#[test]
#[ignore = "scale test: see the command in the module documentation"]
fn hundred_thousand_rows() {
    let _g = serial();
    let t = Instant::now();
    reyin_alloc_probe::reset();
    let base = reyin_alloc_probe::live_bytes();

    // The caller's input is part of the process and is counted.
    let spec_records = text_records(100_000);
    let input_peak = reyin_alloc_probe::peak_bytes();
    let mut spec = BatchSpec::new(
        TemplateRef::Document(Box::new(text_template())),
        spec_records,
        PrinterId("p".into()),
    );
    spec.copies = 10;
    spec.render_time = Some(time::OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap());
    let plan = block_on(plan_batch(
        &Quiet,
        &Engine::new(),
        spec,
        &BatchConfig::default(),
        PlanOrigin::unattended(),
        &Budget::default(),
    ))
    .unwrap();
    let plan_peak = reyin_alloc_probe::peak_bytes();
    let p = plan.preview();
    assert_eq!(p.ready, 100_000);
    assert_eq!(p.chunks, 1_000);
    assert_eq!(
        plan.chunks().iter().map(|c| c.labels).sum::<u32>(),
        1_000_000
    );
    let plan_live = reyin_alloc_probe::live_bytes() - base;

    reyin_alloc_probe::reset();
    let (printed, state) = run_plan(&plan);
    let run_peak = reyin_alloc_probe::peak_bytes();
    assert_eq!(state, BatchState::Completed);
    assert_eq!(printed, 1_000_000);

    eprintln!(
        "SCALE rows=100000 labels=1000000 input_peak={:.1}MiB plan_peak={:.1}MiB \
         plan_live={:.1}MiB run_peak={:.1}MiB ({:?})",
        mib(input_peak - base),
        mib(plan_peak - base),
        mib(plan_live),
        mib(run_peak - base),
        t.elapsed()
    );
    assert!(plan_peak < CEILING, "plan peak {} MiB", mib(plan_peak));
    assert!(run_peak < CEILING, "run peak {} MiB", mib(run_peak));
}

// ---- real core ---------------------------------------------------------------------------

struct Rig {
    manager: Manager,
    device: SimDevice,
    printer: PrinterId,
}

async fn open(dir: &Path) -> Rig {
    let provider = SimProvider::new();
    let device = SimDevice::new(Emulator::Zpl, PROFILE_ZPL, "scale");
    let address = reyin_model::transport::DeviceAddress {
        kind: reyin_model::transport::TransportKind::Sim,
        address: device.address(),
    };
    provider.add(device.clone());
    let driver: Arc<dyn Driver> = Arc::new(reyin_driver_zpl::ZplDriver);
    let manager = Manager::builder()
        .data_dir(dir)
        .driver(driver)
        .transport(Arc::new(provider))
        .poll_intervals(Duration::from_millis(40), Duration::from_millis(40))
        .build()
        .await
        .unwrap();
    let info = manager.add_manual(address, PROFILE_ZPL).await.unwrap();
    Rig {
        manager,
        device,
        printer: info.id,
    }
}

async fn close(rig: Rig) {
    rig.manager.shutdown().await.ok();
}

/// The asset tag on 40 mm stock, as the wiring tests use it.
fn core_template() -> LabelDocument {
    let doc = reyin_templates::builtin::get("builtin:asset-tag").unwrap();
    let mut v = serde_json::to_value(&doc).unwrap();
    v["media"]["size"]["width"] = 40000.into();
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

fn core_records(n: usize) -> MappedRecords {
    let doc = core_template();
    let mut src = SourceInfo::new(Format::Csv);
    src.name = Some("labels.csv".into());
    src.byte_len = 10;
    src.sha256 = "ab".repeat(32);
    let mut b = TableBuilder::new(src, Limits::default());
    b.headers(["asset_id", "owner"]).unwrap();
    for i in 0..n {
        b.push_text_row(
            i as u64 + 2,
            ["NB-2026-014".to_owned(), format!("owner {}", i + 1)],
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

async fn core_plan(rig: &Rig, rows: usize, copies: u32, chunk: u32) -> BatchPlan {
    let mut s = BatchSpec::new(
        TemplateRef::Document(Box::new(core_template())),
        core_records(rows),
        rig.printer.clone(),
    );
    s.copies = copies;
    s.chunk_size = chunk;
    s.render_time = Some(time::OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap());
    s.title = "scale".into();
    plan_batch(
        &CorePlanHost::new(&rig.manager),
        &Engine::new(),
        s,
        &BatchConfig::default(),
        PlanOrigin::unattended(),
        // A debug build plans 100,000 rows against core in well over the default 10 s.
        &{
            let mut b = Budget::default();
            b.wall_time = Duration::from_secs(1_800);
            b
        },
    )
    .await
    .unwrap()
}

async fn finish<S: reyin_batch::RunnerStore, H: reyin_batch::RunnerHost>(
    r: &mut Runner<S, H>,
    manager: &Manager,
) {
    for _ in 0..40_000 {
        r.drive().await.unwrap();
        if r.is_finished() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let jobs = manager
        .jobs(reyin_core::JobFilter {
            limit: 200,
            ..Default::default()
        })
        .await
        .unwrap();
    let jobs: Vec<_> = jobs.iter().map(|j| (&j.origin, j.state)).collect();
    panic!(
        "the batch did not finish: {:?} {:?} {jobs:?}",
        r.state(),
        r.counts()
    );
}

/// 100,000 rows planned against a real core, written to the journal and the spool, and
/// recovered after a restart, within the ceiling.
#[tokio::test(start_paused = true)]
#[ignore = "scale test: see the command in the module documentation"]
async fn core_journal_hundred_thousand_rows() {
    let _g = serial();
    let dir = tempfile::tempdir().unwrap();
    let t = Instant::now();
    reyin_alloc_probe::reset();
    let base = reyin_alloc_probe::live_bytes();
    let id;
    let (plan_peak, start_peak);
    {
        let rig = open(dir.path()).await;
        let plan = core_plan(&rig, 100_000, 1, 200).await;
        plan_peak = reyin_alloc_probe::peak_bytes();
        assert_eq!(plan.preview().ready, 100_000);
        reyin_alloc_probe::reset();
        let store = CoreStore::new(&rig.manager);
        let started = store.start_batch(&plan, BatchState::Running).await.unwrap();
        start_peak = reyin_alloc_probe::peak_bytes();
        id = started.id;
        drop(plan);
        close(rig).await;
    }
    // The restart: nothing of the plan is left, only the journal and the spool.
    reyin_alloc_probe::reset();
    let rig = open(dir.path()).await;
    let store = CoreStore::new(&rig.manager);
    let rec = store.recover(&BatchConfig::default()).await.unwrap();
    let b = rec.loaded.into_iter().find(|b| b.id == id).expect("loaded");
    let mut r = Runner::recover(
        store,
        CoreRunnerHost::new(&rig.manager),
        b.setup,
        b.recovered,
    )
    .await
    .unwrap();
    let recover_peak = reyin_alloc_probe::peak_bytes();
    assert_eq!(r.state(), BatchState::Paused);
    assert_eq!(r.rows().count(), 100_000);
    // Print the first chunks only: the emulator keeps every byte it is sent.
    r.resume().await.unwrap();
    for _ in 0..40 {
        r.drive().await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let printed = rig.device.printed().len();
    assert!(printed > 0, "nothing printed after the resume");
    let run_peak = reyin_alloc_probe::peak_bytes();
    eprintln!(
        "SCALE core rows=100000 plan_peak={:.1}MiB start_peak={:.1}MiB \
         recover_peak={:.1}MiB resumed_peak={:.1}MiB printed_after_resume={printed} ({:?})",
        mib(plan_peak - base),
        mib(start_peak),
        mib(recover_peak),
        mib(run_peak),
        t.elapsed()
    );
    for (name, v) in [
        ("plan", plan_peak),
        ("start", start_peak),
        ("recover", recover_peak),
        ("resumed", run_peak),
    ] {
        assert!(v < CEILING, "{name} peak {} MiB", mib(v));
    }
    drop(r);
    close(rig).await;
}

// ---- soak --------------------------------------------------------------------------------

/// Many batches through the runner: the heap does not grow with the number of batches.
#[test]
#[ignore = "soak test: see the command in the module documentation"]
fn soak_many_batches_does_not_grow() {
    let _g = serial();
    const BATCHES: usize = 600;
    const WARM: usize = 50;
    let mut at_warm = 0;
    let mut peak_live = 0;
    for i in 0..BATCHES {
        let plan = quiet_plan(40, 3);
        let (printed, state) = run_plan(&plan);
        assert_eq!((printed, state), (120, BatchState::Completed));
        drop(plan);
        if i == WARM {
            at_warm = reyin_alloc_probe::live_bytes();
        }
        if i > WARM {
            peak_live = peak_live.max(reyin_alloc_probe::live_bytes());
        }
    }
    let end = reyin_alloc_probe::live_bytes();
    eprintln!(
        "SOAK batches={BATCHES} live_at_{WARM}={at_warm}B live_end={end}B max_after_warmup={peak_live}B"
    );
    // Measured growth over 550 batches: 0 bytes. 16 KiB of slack for the test harness is under
    // 30 bytes per batch, so a leak of a few dozen bytes per batch fails.
    assert!(end <= at_warm + 16 * 1024, "heap grew: {at_warm} -> {end}");
    assert!(peak_live <= at_warm + 16 * 1024);
}

/// Many restarts of a real core: open, recover, finish the batch the last life left half
/// done, start a new one and "crash" it before its first chunk. Heap, tasks and open files stay flat and
/// every row prints exactly once.
#[tokio::test(start_paused = true)]
#[ignore = "soak test: see the command in the module documentation"]
async fn soak_restarts_do_not_leak() {
    let _g = serial();
    const CYCLES: usize = 40;
    const WARM: usize = 5;
    let dir = tempfile::tempdir().unwrap();
    let mut samples: Vec<(usize, usize, Option<usize>)> = Vec::new();
    let mut finished_rows = 0usize;
    let mut printed_total = 0usize;
    for cycle in 0..CYCLES {
        let rig = open(dir.path()).await;
        let store = CoreStore::new(&rig.manager);
        let rec = store.recover(&BatchConfig::default()).await.unwrap();
        assert!(rec.failed.is_empty() && rec.deferred.is_empty());
        for b in rec.loaded {
            let mut r = Runner::recover(
                CoreStore::new(&rig.manager),
                CoreRunnerHost::new(&rig.manager),
                b.setup,
                b.recovered,
            )
            .await
            .unwrap();
            r.resume().await.unwrap();
            finish(&mut r, &rig.manager).await;
            finished_rows += r.rows().filter(|(_, s)| *s == RowState::Printed).count();
        }
        let last = cycle + 1 == CYCLES;
        let plan = core_plan(&rig, 30, 2, 10).await;
        let started = store.start_batch(&plan, BatchState::Running).await.unwrap();
        let host = CoreRunnerHost::new(&rig.manager);
        host.prime(&started.id, &plan);
        let setup = RunnerSetup::from_plan(started.id.clone(), &plan, &BatchConfig::default());
        let mut r = Runner::new(
            CoreStore::new(&rig.manager),
            host,
            setup,
            plan.chunks().to_vec(),
            BatchState::Running,
        )
        .unwrap();
        if last {
            finish(&mut r, &rig.manager).await;
            finished_rows += r.rows().filter(|(_, s)| *s == RowState::Printed).count();
        } else {
            // The process "dies" before the first chunk is sent. (A job that core paused at
            // shutdown after a send waits for a person's explicit choice instead, see
            // `Runner::resolve_interrupted`; the retry tests cover it.)
        }
        drop(r);
        printed_total += rig.device.printed().len();
        drop(plan);
        close(rig).await;
        // Let aborted tasks and closed files settle.
        tokio::time::sleep(Duration::from_millis(200)).await;
        samples.push((reyin_alloc_probe::live_bytes(), alive_tasks(), open_fds()));
    }
    // Every label of every batch printed once: 30 rows x 2 copies each.
    assert_eq!(finished_rows, CYCLES * 30, "rows finished");
    assert_eq!(printed_total, CYCLES * 60, "labels printed");
    let (live_w, tasks_w, fds_w) = samples[WARM];
    // The last life prints its batch in process and keeps the emulator's log, so the sample
    // before it is the comparison for the heap; tasks and files are compared at the end.
    let (live_e, _, _) = samples[CYCLES - 2];
    let (_, tasks_e, fds_e) = *samples.last().unwrap();
    eprintln!(
        "SOAK restarts={CYCLES} live_at_{WARM}={live_w}B live_end={live_e}B tasks {tasks_w}->{tasks_e} fds {fds_w:?}->{fds_e:?}"
    );
    // Measured growth over 35 restarts: about 4.5 KB; 32 KiB is under 1 KiB per restart.
    assert!(
        live_e <= live_w + 32 * 1024,
        "heap grew: {live_w} -> {live_e}"
    );
    assert!(tasks_e <= tasks_w, "tasks grew: {tasks_w} -> {tasks_e}");
    match (fds_w, fds_e) {
        (Some(a), Some(b)) => assert!(b <= a, "open files grew: {a} -> {b}"),
        _ => eprintln!(
            "SOAK SKIPPED the open-file check: neither /proc/self/fd nor /dev/fd can be listed here"
        ),
    }
}
