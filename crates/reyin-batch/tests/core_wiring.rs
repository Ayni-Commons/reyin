//! The batch layer wired to a real core `Manager`, the journal and the printer emulators.
//!
//! No hardware and no firmware: the emulators show what core sends, not what a real printer
//! does ("no firmware coverage"). Every run prints through `reyin-sim`.
#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use reyin_batch::{
    BatchConfig, BatchError, BatchId, BatchPauseReason, BatchPlan, BatchSpec, BatchState,
    ChunkSubmission, ControlCharPolicy, CorePlanHost, CoreRunnerHost, CoreStore, IssueKind,
    JobSnapshot, PlanOrigin, RowState, RowUpdate, Runner, RunnerHost, RunnerSetup, RunnerStore,
    TemplateRef, plan_batch,
};
use reyin_core::{JobFilter, JobOrigin, JobState, Manager};
use reyin_data::{
    Budget, ColumnBinding, ColumnMapping, ColumnRef, Format, Limits, MappedRecords, SourceInfo,
    TableBuilder, ValidateOptions, map,
};
use reyin_model::driver::Driver;
use reyin_model::ids::{JobId, PrinterId};
use reyin_model::label::LabelDocument;
use reyin_model::{Error, ErrorCode};
use reyin_sim::{Emulator, SimDevice, SimProvider};
use reyin_templates::Engine;

#[path = "../../../tests/corpus/gate.rs"]
mod gate;

const SAMPLE_ASSET: &str = "NB-2026-014";
const PROFILE_ZPL: &str = "zebra-zd421-203";

// ---- rig -------------------------------------------------------------------------------

struct Rig {
    manager: Manager,
    device: SimDevice,
    printer: PrinterId,
}

async fn open(dir: &Path, emulator: Emulator, profile: &str, driver: Arc<dyn Driver>) -> Rig {
    open_faulty(dir, emulator, profile, driver, Vec::new()).await
}

/// A rig whose printer has scripted faults (for example paper out after a label).
async fn open_faulty(
    dir: &Path,
    emulator: Emulator,
    profile: &str,
    driver: Arc<dyn Driver>,
    faults: Vec<reyin_sim::Fault>,
) -> Rig {
    let provider = SimProvider::new();
    let device = SimDevice::new(emulator, profile, "wiring").with_faults(faults);
    let address = reyin_model::transport::DeviceAddress {
        kind: reyin_model::transport::TransportKind::Sim,
        address: device.address(),
    };
    provider.add(device.clone());
    let manager = Manager::builder()
        .data_dir(dir)
        .driver(driver)
        .transport(Arc::new(provider))
        .poll_intervals(Duration::from_millis(40), Duration::from_millis(40))
        .build()
        .await
        .unwrap();
    let info = manager.add_manual(address, profile).await.unwrap();
    Rig {
        manager,
        device,
        printer: info.id,
    }
}

fn zpl() -> Arc<dyn Driver> {
    Arc::new(reyin_driver_zpl::ZplDriver)
}

/// A driver that reports `automation_safe = false` whatever the real one says: it stands for
/// a driver that has not passed the hostile-value corpus.
struct Unvouched(Arc<dyn Driver>);

impl Driver for Unvouched {
    fn raw_filter(
        &self,
        profile: &reyin_model::device::DeviceProfile,
    ) -> Option<reyin_model::driver::RawFilter> {
        self.0.raw_filter(profile)
    }
    fn id(&self) -> &'static str {
        self.0.id()
    }
    fn language(&self) -> reyin_model::document::Language {
        self.0.language()
    }
    fn capabilities(
        &self,
        p: &reyin_model::device::DeviceProfile,
    ) -> reyin_model::capabilities::Capabilities {
        self.0.capabilities(p)
    }
    fn automation_safe(&self) -> bool {
        false
    }
    fn native_copies(&self, p: &reyin_model::device::DeviceProfile) -> bool {
        self.0.native_copies(p)
    }
    fn printable_width(
        &self,
        p: &reyin_model::device::DeviceProfile,
        o: &reyin_model::options::ResolvedOptions,
    ) -> Result<reyin_model::units::Dots, Error> {
        self.0.printable_width(p, o)
    }
    fn new_job(
        &self,
        p: &reyin_model::device::DeviceProfile,
        s: &reyin_model::raster::JobSetup,
    ) -> Result<Box<dyn reyin_model::driver::JobEncoder>, Error> {
        self.0.new_job(p, s)
    }
    fn settings_commands(
        &self,
        p: &reyin_model::device::DeviceProfile,
        o: &reyin_model::options::ResolvedOptions,
        out: &mut Vec<u8>,
    ) -> Result<(), Error> {
        self.0.settings_commands(p, o, out)
    }
    fn status_query(&self) -> Option<reyin_model::driver::StatusQuery> {
        self.0.status_query()
    }
    fn parse_status(&self, r: &[u8]) -> Result<reyin_model::driver::StatusParse, Error> {
        self.0.parse_status(r)
    }
    fn probe(&self) -> Option<reyin_model::driver::ProbeQuery> {
        self.0.probe()
    }
    fn parse_probe(&self, r: &[u8]) -> Option<reyin_model::driver::Identity> {
        self.0.parse_probe(r)
    }
    fn confirmation(&self) -> reyin_model::driver::Confirmation {
        self.0.confirmation()
    }
    fn cancel_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.cancel_commands(out)
    }
    fn feed_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.feed_commands(out)
    }
    fn validate_options(&self, o: &serde_json::Value) -> Vec<String> {
        self.0.validate_options(o)
    }
    fn calibrate_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.calibrate_commands(out)
    }
    fn identify_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.identify_commands(out)
    }
}

// ---- data ------------------------------------------------------------------------------

/// The built-in asset tag on 40 mm stock without its wide barcode (a 44 mm symbol does not
/// fit the head of a 300 dpi Brother, so preflight refuses it), and with the owner line
/// clipped at its frame so a long hostile value cannot run into the QR code, which would
/// fail the symbol check at print time (a layout limit of the sample template, not an
/// injection).
fn template() -> LabelDocument {
    template_wide(40_000)
}

/// The same template on stock `width_um` wide (Brother QL only has listed tape widths).
fn template_wide(width_um: i64) -> LabelDocument {
    let doc = reyin_templates::builtin::get("builtin:asset-tag").unwrap();
    let mut v = serde_json::to_value(&doc).unwrap();
    v["media"]["size"]["width"] = width_um.into();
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

/// `n` rows `(owner, asset id)`; the source has reader-like provenance (a name), so it is
/// an external data source.
fn records(rows: &[(String, String)]) -> MappedRecords {
    let doc = template();
    let mut src = SourceInfo::new(Format::Csv);
    src.name = Some("labels.csv".into());
    src.byte_len = 10;
    src.sha256 = "ab".repeat(32);
    let mut b = TableBuilder::new(src, Limits::default());
    b.headers(["asset_id", "owner"]).unwrap();
    for (i, (owner, asset)) in rows.iter().enumerate() {
        b.push_text_row(i as u64 + 2, [asset.clone(), owner.clone()])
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

fn benign(n: usize) -> Vec<(String, String)> {
    (1..=n)
        .map(|i| (format!("owner {i}"), SAMPLE_ASSET.to_string()))
        .collect()
}

fn spec_of(recs: MappedRecords, printer: &PrinterId, copies: u32, chunk: u32) -> BatchSpec {
    let mut s = BatchSpec::new(
        TemplateRef::Document(Box::new(template())),
        recs,
        printer.clone(),
    );
    s.copies = copies;
    s.chunk_size = chunk;
    s.render_time = Some(time::OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap());
    s.title = "wiring".into();
    s
}

/// A spec that does not pin the render time (the plan takes "now").
fn spec_unpinned(recs: MappedRecords, printer: &PrinterId, copies: u32, chunk: u32) -> BatchSpec {
    let mut s = spec_of(recs, printer, copies, chunk);
    s.render_time = None;
    s
}

async fn plan_with(
    rig: &Rig,
    spec: BatchSpec,
    config: &BatchConfig,
    origin: PlanOrigin,
) -> Result<BatchPlan, BatchError> {
    plan_batch(
        &CorePlanHost::new(&rig.manager),
        &Engine::new(),
        spec,
        config,
        origin,
        &Budget::default(),
    )
    .await
}

async fn plan(rig: &Rig, spec: BatchSpec) -> BatchPlan {
    plan_with(rig, spec, &BatchConfig::default(), PlanOrigin::unattended())
        .await
        .unwrap()
}

/// Start `plan` and drive it to the end.
async fn run_to_end<S: RunnerStore, H: RunnerHost>(r: &mut Runner<S, H>) {
    for _ in 0..4000 {
        r.drive().await.unwrap();
        if r.is_finished() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the batch did not finish: {:?} {:?}", r.state(), r.counts());
}

async fn start(rig: &Rig, plan: &BatchPlan) -> (BatchId, CoreStore, CoreRunnerHost) {
    let store = CoreStore::new(&rig.manager);
    let host = CoreRunnerHost::new(&rig.manager);
    let started = store.start_batch(plan, BatchState::Running).await.unwrap();
    assert!(started.created);
    host.prime(&started.id, plan);
    (started.id, store, host)
}

fn runner(
    id: &BatchId,
    plan: &BatchPlan,
    store: CoreStore,
    host: CoreRunnerHost,
) -> Runner<CoreStore, CoreRunnerHost> {
    let setup = RunnerSetup::from_plan(id.clone(), plan, &BatchConfig::default());
    Runner::new(
        store,
        host,
        setup,
        plan.chunks().to_vec(),
        BatchState::Running,
    )
    .unwrap()
}

// ---- hostile matrix (BAT-61, BAT-62) -----------------------------------------------------

struct Case {
    name: &'static str,
    emulator: Emulator,
    profile: &'static str,
    driver: Arc<dyn Driver>,
}

fn cases() -> Vec<Case> {
    vec![
        Case {
            name: "zpl",
            emulator: Emulator::Zpl,
            profile: PROFILE_ZPL,
            driver: zpl(),
        },
        Case {
            name: "epl",
            emulator: Emulator::Epl,
            profile: "generic-epl-203",
            driver: Arc::new(reyin_driver_epl::EplDriver),
        },
        Case {
            name: "cpcl",
            emulator: Emulator::Cpcl,
            profile: "generic-cpcl-203",
            driver: Arc::new(reyin_driver_cpcl::CpclDriver),
        },
        Case {
            name: "tspl",
            emulator: Emulator::Tspl,
            profile: "generic-tspl-203",
            driver: Arc::new(reyin_driver_tspl::TsplDriver),
        },
        Case {
            name: "escpos",
            emulator: Emulator::EscPos,
            profile: "phomemo-m110",
            driver: Arc::new(reyin_driver_escpos::EscPosDriver),
        },
        Case {
            name: "dymo",
            emulator: Emulator::DymoLw4,
            profile: "dymo-lw450",
            driver: Arc::new(reyin_driver_dymo::DymoDriver),
        },
        Case {
            name: "brother-ql",
            emulator: Emulator::BrotherQl,
            profile: "brother-ql-820nwb",
            driver: Arc::new(reyin_driver_brother_ql::BrotherQlDriver),
        },
        Case {
            name: "niimbot",
            emulator: Emulator::Niimbot,
            profile: "niimbot-b1",
            driver: Arc::new(reyin_driver_niimbot::NiimbotDriver),
        },
    ]
}

/// One hostile matrix run: three benign rows, then every corpus value as the owner of one
/// row, two copies each. Returns the ready rows, the pages printed and the refused rows.
async fn hostile_run(case: &Case, mode: gate::Mode) -> (u32, usize, Vec<(u32, IssueKind)>) {
    let dir = tempfile::tempdir().unwrap();
    let rig = open(
        dir.path(),
        case.emulator,
        case.profile,
        Arc::clone(&case.driver),
    )
    .await;
    let mut rows = benign(3);
    rows.extend(
        gate::corpus()
            .into_iter()
            .map(|e| (e.value, SAMPLE_ASSET.to_string())),
    );
    // Hostile values are written into the records directly: a data file would be refused
    // at read with `E-NUL`, and the matrix tests the batch layer's own policy.
    let mut recs = records(&benign(rows.len()));
    for (i, (owner, asset)) in rows.iter().enumerate() {
        recs.records[i].insert("owner".into(), owner.clone().into());
        recs.records[i].insert("asset_id".into(), asset.clone().into());
    }
    let cfg = match mode {
        gate::Mode::Allow => BatchConfig::default().with_control_chars(ControlCharPolicy::Allow),
        gate::Mode::Reject => BatchConfig::default(),
    };
    let mut spec = spec_of(recs, &rig.printer, 2, 20);
    if case.name == "brother-ql" {
        // 62 mm tape: the QL media table has no 40 mm stock.
        spec.template = TemplateRef::Document(Box::new(template_wide(62_000)));
    }
    let p = plan_with(&rig, spec, &cfg, PlanOrigin::unattended())
        .await
        .unwrap_or_else(|e| panic!("{} {mode:?}: plan failed: {e}", case.name));
    assert!(p.preview().startable, "{}: not startable", case.name);
    let ready = p.preview().ready;
    let refused = p
        .preview()
        .invalid_rows
        .iter()
        .map(|r| (r.row_no, r.issue.kind))
        .collect();
    let (id, store, host) = start(&rig, &p).await;
    let mut r = runner(&id, &p, store, host);
    // The device has its own clock; keep it moving so page replies arrive (the Brother QL
    // emulator needs it for jobs of more than a few pages).
    let clock = rig.device.clone();
    let ticker = tokio::spawn(async move {
        loop {
            clock.advance_time(Duration::from_secs(120));
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });
    for _ in 0..4000 {
        r.drive().await.unwrap();
        if r.is_finished() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    ticker.abort();
    assert!(r.is_finished(), "{}: the batch did not finish", case.name);
    let bad: Vec<_> = r.rows().filter(|(_, s)| *s != RowState::Printed).collect();
    assert_eq!(r.state(), BatchState::Completed, "{} {bad:?}", case.name);
    (ready, rig.device.printed().len(), refused)
}

/// `only_brother` runs the Brother QL case alone: its emulator needs the device clock driven in
/// real time (a paused tokio clock jumps over the device's replies), so it has its own tests.
async fn matrix(mode: gate::Mode, only_brother: bool) {
    let corpus = gate::corpus();
    for case in cases() {
        if (case.name == "brother-ql") != only_brother {
            continue;
        }
        let (ready, pages, refused) = hostile_run(&case, mode).await;
        // Exactly one page per ready row per copy: a hostile value adds no page and removes
        // none (BAT-61).
        assert_eq!(pages, ready as usize * 2, "{} {mode:?}", case.name);
        assert_eq!(
            ready as usize + refused.len(),
            3 + corpus.len(),
            "{}",
            case.name
        );
        for (i, e) in corpus.iter().enumerate() {
            let row_no = 4 + i as u32;
            let kind = refused.iter().find(|(n, _)| *n == row_no).map(|(_, k)| *k);
            match mode {
                // A value with a control character prints no page (BAT-25).
                gate::Mode::Reject if gate::reject_policy_stops(&e.value) => {
                    assert_eq!(kind, Some(IssueKind::Control), "{} {}", case.name, e.id);
                }
                // The batch policy is stricter than the gate's: it also refuses bidi marks.
                gate::Mode::Reject => assert!(
                    matches!(kind, None | Some(IssueKind::Template | IssueKind::Control)),
                    "{} {} {kind:?}",
                    case.name,
                    e.id
                ),
                // Allow reaches the driver; only the template's own limits (length) refuse.
                _ => assert!(
                    matches!(kind, None | Some(IssueKind::Template)),
                    "{} {} {kind:?}",
                    case.name,
                    e.id
                ),
            }
        }
        match mode {
            gate::Mode::Allow => assert!(
                ready > 3 + 20,
                "{}: hostile rows reach the driver",
                case.name
            ),
            gate::Mode::Reject => assert!(ready >= 3 && ready < 3 + corpus.len() as u32 - 10),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn hostile_matrix_reject_mode_all_emulators() {
    matrix(gate::Mode::Reject, false).await;
}

#[tokio::test(start_paused = true)]
async fn hostile_matrix_allow_mode_all_emulators() {
    matrix(gate::Mode::Allow, false).await;
}

#[tokio::test]
async fn hostile_matrix_reject_mode_brother_ql() {
    matrix(gate::Mode::Reject, true).await;
}

#[tokio::test]
async fn hostile_matrix_allow_mode_brother_ql() {
    matrix(gate::Mode::Allow, true).await;
}

// ---- the unsafe driver and the sealed local origin (BAT-62, BAT-63, BAT-78) ------------

/// A plan with no printable row is refused by `start_batch`; no batch is stored.
#[tokio::test(start_paused = true)]
async fn a_plan_with_no_ready_row_creates_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let mut recs = records(&benign(2));
    for r in &mut recs.records {
        r.insert("asset_id".into(), serde_json::json!("bad\u{0}"));
    }
    let p = plan(&rig, spec_of(recs, &rig.printer, 1, 10)).await;
    assert_eq!(p.preview().ready, 0);
    assert_eq!(p.preview().invalid, 2);
    assert!(!p.preview().startable);
    let store = CoreStore::new(&rig.manager);
    let err = store
        .start_batch(&p, BatchState::Running)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::EUnsupportedOption);
    assert!(store.log().load_unfinished().await.unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn unsafe_driver_blocks_plan_and_chunk_path() {
    let dir = tempfile::tempdir().unwrap();
    let rig = open(
        dir.path(),
        Emulator::Zpl,
        PROFILE_ZPL,
        Arc::new(Unvouched(zpl())),
    )
    .await;
    // Plan: blocked with the stable slug, nothing can start.
    let p = plan(&rig, spec_of(records(&benign(3)), &rig.printer, 1, 10)).await;
    assert!(!p.preview().startable);
    assert_eq!(
        p.preview().blocking[0].slug,
        reyin_batch::SLUG_DRIVER_NOT_AUTOMATION_SAFE
    );
    let store = CoreStore::new(&rig.manager);
    let err = store
        .start_batch(&p, BatchState::Running)
        .await
        .unwrap_err();
    assert_eq!(err.code(), ErrorCode::EUnsupportedOption);
    assert!(store.log().load_unfinished().await.unwrap().is_empty());

    // Chunk path: a plan built for a safe printer and sent to this one is refused by the
    // host and by core before any page; rows fail, nothing prints.
    let safe_dir = tempfile::tempdir().unwrap();
    let safe_rig = open(safe_dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let mut p2 = plan(
        &safe_rig,
        spec_of(records(&benign(2)), &safe_rig.printer, 1, 10),
    )
    .await;
    p2 = retarget(p2, &rig.printer);
    let (id, store, host) = start(&rig, &p2).await;
    let mut r = runner(&id, &p2, store, host);
    run_to_end(&mut r).await;
    assert_eq!(rig.device.printed().len(), 0);
    assert!(
        r.rows()
            .all(|(_, s)| s == RowState::Failed(ErrorCode::EUnsupportedOption))
    );
}

/// The same plan aimed at another printer id (a test stand-in for a plan made earlier).
fn retarget(plan: BatchPlan, _printer: &PrinterId) -> BatchPlan {
    // The plan is opaque; the test helper below rebuilds it through the crate's test hook.
    plan.with_printer_for_tests(_printer.clone())
}

// ---- idempotency (BAT-57) and submit-once -----------------------------------------------

#[tokio::test(start_paused = true)]
async fn same_key_same_plan_returns_the_batch_and_other_plan_conflicts() {
    let dir = tempfile::tempdir().unwrap();
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let store = CoreStore::new(&rig.manager);
    let key = "flow:run-1:step-2";
    let mk = |n: usize| {
        let mut s = spec_of(records(&benign(n)), &rig.printer, 1, 10);
        s.idempotency_key = Some(key.into());
        s
    };
    let a = plan(&rig, mk(3)).await;
    let first = store.start_batch(&a, BatchState::Pending).await.unwrap();
    assert!(first.created);
    // A retry after a timeout: same key, same plan, no second batch.
    let a2 = plan(&rig, mk(3)).await;
    let again = store.start_batch(&a2, BatchState::Pending).await.unwrap();
    assert_eq!(again.id, first.id);
    assert!(!again.created);
    assert_eq!(store.log().load_unfinished().await.unwrap().len(), 1);
    // The same key with another plan is a conflict, and creates nothing.
    let b = plan(&rig, mk(4)).await;
    let err = store
        .start_batch(&b, BatchState::Pending)
        .await
        .unwrap_err();
    assert!(matches!(err, BatchError::IdempotencyConflict));
    assert_eq!(err.code(), ErrorCode::EBatchIdempotencyConflict);
    assert_eq!(store.log().load_unfinished().await.unwrap().len(), 1);
}

/// A host that can lose a reply (the job exists, the caller sees a timeout) or hide the
/// lookup once, to drive the runner into every uncertain corner.
struct Flaky {
    inner: CoreRunnerHost,
    lose_reply: AtomicU32,
    hide_lookup: AtomicU32,
    submits: AtomicU32,
}

impl Flaky {
    fn new(inner: CoreRunnerHost, lose_reply: u32, hide_lookup: u32) -> Self {
        Self {
            inner,
            lose_reply: AtomicU32::new(lose_reply),
            hide_lookup: AtomicU32::new(hide_lookup),
            submits: AtomicU32::new(0),
        }
    }
}

fn take(c: &AtomicU32) -> bool {
    c.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok()
}

impl RunnerHost for Flaky {
    async fn submit_chunk(&self, chunk: &ChunkSubmission<'_>) -> Result<JobId, Error> {
        self.submits.fetch_add(1, Ordering::SeqCst);
        let job = self.inner.submit_chunk(chunk).await;
        if job.is_ok() && take(&self.lose_reply) {
            return Err(Error::retryable(ErrorCode::ETransportTimeout, "lost reply"));
        }
        job
    }
    async fn find_chunk_job(&self, b: &BatchId, n: u32) -> Result<Option<JobId>, Error> {
        if take(&self.hide_lookup) {
            return Ok(None);
        }
        self.inner.find_chunk_job(b, n).await
    }
    async fn job_snapshot(&self, j: &JobId) -> Result<JobSnapshot, Error> {
        self.inner.job_snapshot(j).await
    }
    async fn cancel_job(&self, j: &JobId) -> Result<(), Error> {
        self.inner.cancel_job(j).await
    }
}

async fn batch_jobs(m: &Manager) -> Vec<(String, u32)> {
    let mut out: Vec<(String, u32)> = m
        .jobs(JobFilter {
            limit: 200,
            ..Default::default()
        })
        .await
        .unwrap()
        .into_iter()
        .filter_map(|j| match j.origin {
            JobOrigin::Batch { batch, chunk } => Some((batch, chunk)),
            _ => None,
        })
        .collect();
    out.sort();
    out
}

#[tokio::test(start_paused = true)]
async fn lost_reply_and_hidden_lookup_never_print_a_chunk_twice() {
    let dir = tempfile::tempdir().unwrap();
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let p = plan(&rig, spec_of(records(&benign(6)), &rig.printer, 2, 2)).await;
    assert_eq!(p.chunks().len(), 3);
    let (id, store, host) = start(&rig, &p).await;
    // Chunk 1: the reply is lost and the first lookup sees nothing: the runner pauses and
    // sends nothing blind. Then the lookup is hidden once more, so the runner submits the
    // chunk again: core refuses the second job for one chunk, and the runner adopts the first.
    let flaky = Flaky::new(host, 1, 2);
    let setup = RunnerSetup::from_plan(id.clone(), &p, &BatchConfig::default());
    let mut r = Runner::new(
        store,
        flaky,
        setup,
        p.chunks().to_vec(),
        BatchState::Running,
    )
    .unwrap();
    let first = r.drive().await;
    assert!(first.is_err(), "the lost reply surfaces");
    assert_eq!(r.state(), BatchState::Paused);
    assert_eq!(r.pause_reason(), Some(&BatchPauseReason::Error));
    r.resume().await.unwrap();
    run_to_end(&mut r).await;
    assert_eq!(r.state(), BatchState::Completed);
    // 6 rows x 2 copies, exactly once.
    assert_eq!(rig.device.printed().len(), 12);
    let jobs = batch_jobs(&rig.manager).await;
    assert_eq!(jobs.len(), 3, "one core job per chunk: {jobs:?}");
}

#[tokio::test(start_paused = true)]
async fn core_refuses_a_second_job_for_the_same_chunk() {
    let dir = tempfile::tempdir().unwrap();
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let p = plan(&rig, spec_of(records(&benign(2)), &rig.printer, 1, 5)).await;
    let (id, store, host) = start(&rig, &p).await;
    let mut r = runner(&id, &p, store, host);
    run_to_end(&mut r).await;
    assert_eq!(rig.device.printed().len(), 2);
    // A second job for the same (batch, chunk), sent straight to core: refused with the
    // dedicated code, and nothing more prints.
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    let Err(e) = printer
        .submit_with(reyin_core::SubmitRequest {
            document: reyin_core::Document::Label {
                doc: Box::new(template()),
                data: vec![serde_json::Map::new()],
            },
            options: Default::default(),
            title: "twin".into(),
            origin: JobOrigin::Batch {
                batch: id.to_string(),
                chunk: 1,
            },
            hold: false,
            reprint_safe: false,
            contains_secrets: false,
            render_time: None,
            untrusted_values: true,
            value_source: Default::default(),
        })
        .await
    else {
        panic!("a twin job must be refused");
    };
    assert_eq!(e.code, ErrorCode::EBatchIdempotencyConflict);
    assert_eq!(rig.device.printed().len(), 2);
    assert_eq!(batch_jobs(&rig.manager).await.len(), 1);
    // The journal's own older check still refuses to queue the chunk again.
    let mut r2 = runner(
        &id,
        &p,
        CoreStore::new(&rig.manager),
        CoreRunnerHost::new(&rig.manager),
    );
    assert!(r2.drive().await.is_err());
    assert_eq!(rig.device.printed().len(), 2);
}

// ---- retry with an unpinned render time (BAT-57) ------------------------------------------

#[tokio::test(start_paused = true)]
async fn retry_without_a_pinned_time_after_a_lost_reply_returns_the_batch() {
    let dir = tempfile::tempdir().unwrap();
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let store = CoreStore::new(&rig.manager);
    let mk = || {
        let mut s = spec_unpinned(records(&benign(3)), &rig.printer, 1, 10);
        s.idempotency_key = Some("flow:run-9:step-1".into());
        s
    };
    let first = plan(&rig, mk()).await;
    let a = store
        .start_batch(&first, BatchState::Pending)
        .await
        .unwrap();
    assert!(a.created);
    // The reply is lost; the caller plans again a moment later, so "now" is different.
    std::thread::sleep(Duration::from_millis(20));
    let second = plan(&rig, mk()).await;
    assert_ne!(first.render_time(), second.render_time());
    assert_eq!(first.digest(), second.digest());
    let b = store
        .start_batch(&second, BatchState::Pending)
        .await
        .unwrap();
    assert_eq!(b.id, a.id);
    assert!(!b.created);
    assert_eq!(store.log().load_unfinished().await.unwrap().len(), 1);
    // The stored batch keeps the first pinned time.
    let info = store.log().info(a.id.as_str()).await.unwrap();
    assert_eq!(
        info.render_time.unix_timestamp(),
        first.render_time().unix_timestamp()
    );
}

#[tokio::test(start_paused = true)]
async fn the_digest_covers_origin_and_secret_presence() {
    let dir = tempfile::tempdir().unwrap();
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let store = CoreStore::new(&rig.manager);
    let mk = |secrets: bool| {
        let mut recs = records(&benign(2));
        recs.contains_secrets = secrets;
        let mut s = spec_of(recs, &rig.printer, 1, 10);
        s.idempotency_key = Some("key-origin".into());
        s
    };
    let a = plan(&rig, mk(false)).await;
    store.start_batch(&a, BatchState::Pending).await.unwrap();
    // Same data, a person-started origin: another request.
    let local = plan_with(
        &rig,
        mk(false),
        &BatchConfig::default(),
        PlanOrigin::local_file(reyin_batch::LocalFileProof::for_tests()),
    )
    .await
    .unwrap();
    assert_ne!(a.digest(), local.digest());
    assert!(matches!(
        store.start_batch(&local, BatchState::Pending).await,
        Err(BatchError::IdempotencyConflict)
    ));
    // Same data with secrets present: another request.
    let secret = plan(&rig, mk(true)).await;
    assert_ne!(a.digest(), secret.digest());
    assert!(matches!(
        store.start_batch(&secret, BatchState::Pending).await,
        Err(BatchError::IdempotencyConflict)
    ));
}

// ---- a long value over the QR code ----------------------------------------------

/// The shipped asset tag as it is: its owner line is not clipped, so a long value runs over
/// the QR code. Preflight composes the label and decodes the symbol, so the one crafted row
/// is refused at plan time (`QrFit`, `E_QR_VERIFY_FAILED`); the rest of its would-be chunk is
/// built without it and prints. Nothing of the refused row reaches the printer.
#[tokio::test(start_paused = true)]
async fn long_owner_over_the_qr_refuses_only_that_row_before_any_chunk_is_built() {
    let dir = tempfile::tempdir().unwrap();
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let doc = reyin_templates::builtin::get("builtin:asset-tag").unwrap();
    let mut recs = records(&benign(6));
    for r in &mut recs.records {
        r.insert("asset_id".into(), SAMPLE_ASSET.into());
    }
    // Row 3 (file row 4) is the crafted one: 40 characters, the most the variable allows.
    recs.records[2].insert("owner".into(), "W".repeat(40).into());
    let mut spec = BatchSpec::new(
        TemplateRef::Document(Box::new(doc)),
        recs,
        rig.printer.clone(),
    );
    spec.chunk_size = 3;
    spec.render_time = Some(time::OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap());
    let p = plan(&rig, spec).await;
    assert_eq!(p.preview().ready, 5);
    let refused: Vec<_> = p
        .preview()
        .invalid_rows
        .iter()
        .map(|r| (r.issue.kind, r.issue.code))
        .collect();
    assert_eq!(
        refused,
        [(IssueKind::QrFit, ErrorCode::EQrVerifyFailed)],
        "only the crafted row is refused"
    );
    let (id, store, host) = start(&rig, &p).await;
    let mut r = runner(&id, &p, store, host);
    run_to_end(&mut r).await;
    // Every accepted row prints, once; the refused row sent nothing (no half-printed chunk).
    assert_eq!(rig.device.printed().len(), 5);
    assert!(
        r.rows().all(|(_, s)| s == RowState::Printed),
        "{:?}",
        r.counts()
    );
    assert_eq!(r.state(), BatchState::Completed);
}

// ---- no values in the journal, files or errors (CORE-11, BAT-55, BAT-76) -------------------

fn scan(dir: &Path, needle: &[u8], hits: &mut Vec<String>) {
    for e in std::fs::read_dir(dir).unwrap().flatten() {
        let p = e.path();
        if p.is_dir() {
            scan(&p, needle, hits);
        } else if let Ok(bytes) = std::fs::read(&p)
            && bytes.windows(needle.len()).any(|w| w == needle)
        {
            hits.push(p.file_name().unwrap().to_string_lossy().into_owned());
        }
    }
}

#[tokio::test(start_paused = true)]
async fn automation_batch_stores_only_mapped_values() {
    let dir = tempfile::tempdir().unwrap();
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let mut recs = records(&benign(2));
    // A payload field the template never declared reached the records.
    for r in &mut recs.records {
        r.insert(
            "raw_payload".into(),
            "PAYLOAD-MARKER-7f3a unmapped webhook body".into(),
        );
        r.insert("owner".into(), "MAPPED-OWNER-9c1e".into());
    }
    let p = plan(&rig, spec_of(recs, &rig.printer, 1, 10)).await;
    let store = CoreStore::new(&rig.manager);
    // Pending: nothing is printed, so the only copy of the values is the records file.
    let started = store.start_batch(&p, BatchState::Pending).await.unwrap();

    let mut payload = Vec::new();
    scan(dir.path(), b"PAYLOAD-MARKER-7f3a", &mut payload);
    assert!(payload.is_empty(), "payload stored in {payload:?}");
    let mut owner = Vec::new();
    scan(dir.path(), b"MAPPED-OWNER-9c1e", &mut owner);
    // The mapped value lives in the hashed records file and nowhere else (BAT-55).
    assert_eq!(owner, ["records.jsonl"], "{owner:?}");
    let info = store.log().info(started.id.as_str()).await.unwrap();
    assert!(!info.options_json.contains("MAPPED-OWNER"));
    assert!(!info.options_json.contains("PAYLOAD"));
}

// ---- secrets (BAT-52) ---------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn secret_batch_is_not_stored_and_recovers_interrupted() {
    let dir = tempfile::tempdir().unwrap();
    let id;
    {
        let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
        let mut recs = records(&benign(3));
        recs.contains_secrets = true;
        let p = plan(&rig, spec_of(recs, &rig.printer, 1, 1)).await;
        assert!(p.contains_secrets());
        let (bid, store, host) = start(&rig, &p).await;
        id = bid.clone();
        let mut one = BatchConfig::default();
        one.window = 1;
        let setup = RunnerSetup::from_plan(bid.clone(), &p, &one);
        let mut r = Runner::new(
            store.clone(),
            host,
            setup,
            p.chunks().to_vec(),
            BatchState::Running,
        )
        .unwrap();
        // Chunk 1 only (window 1), then the process "dies".
        r.drive().await.unwrap();
        for _ in 0..200 {
            let jobs = rig
                .manager
                .jobs(JobFilter {
                    limit: 50,
                    ..Default::default()
                })
                .await
                .unwrap();
            if jobs.iter().all(|j| j.state.is_terminal()) && rig.device.printed().len() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(rig.device.printed().len(), 1);
        let info = store.log().info(bid.as_str()).await.unwrap();
        assert!(!info.resumable && info.contains_secrets && info.records_sha256.is_none());
        let mut found = Vec::new();
        scan(dir.path(), b"owner 1", &mut found);
        assert!(
            !found.iter().any(|f| f == "records.jsonl"),
            "no records file for a secret batch: {found:?}"
        );
        drop(r);
        rig.manager.clone().shutdown().await.ok();
    }
    // Restart.
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let store = CoreStore::new(&rig.manager);
    let host = CoreRunnerHost::new(&rig.manager);
    let mut loaded = store
        .load_unfinished(&BatchConfig::default())
        .await
        .unwrap();
    assert_eq!(loaded.len(), 1);
    let b = loaded.remove(0);
    assert_eq!(b.id, id);
    let mut r = Runner::recover(store, host, b.setup, b.recovered)
        .await
        .unwrap();
    // Needs a person: the unprinted rows are doubtful, the batch is done with failures and
    // nothing is sent again.
    r.drive().await.unwrap();
    assert_eq!(r.state(), BatchState::CompletedWithFailures);
    let states: Vec<RowState> = r.rows().map(|(_, s)| s).collect();
    assert_eq!(states[0], RowState::Printed);
    assert_eq!(&states[1..], [RowState::Interrupted, RowState::Interrupted]);
    assert_eq!(rig.device.printed().len(), 0);
}

/// A secret batch with chunk jobs still in core at a restart: core holds them (their values
/// were never stored), and recovery cancels them, since nothing can ever send them again. No
/// job of the batch is left behind where no item and no Stop reaches it.
#[tokio::test(start_paused = true)]
async fn a_secret_batch_cancels_its_held_chunk_jobs_at_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    {
        let rig = open_faulty(
            dir.path(),
            Emulator::Zpl,
            PROFILE_ZPL,
            zpl(),
            vec![reyin_sim::Fault::PaperOutAfterLabels(1)],
        )
        .await;
        let mut recs = records(&benign(3));
        recs.contains_secrets = true;
        let p = plan(&rig, spec_of(recs, &rig.printer, 1, 1)).await;
        let (bid, store, host) = start(&rig, &p).await;
        let mut r = runner(&bid, &p, store, host);
        // Window 2: chunks 1 and 2 reach core, and the paper runs out after the first label.
        r.drive().await.unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(rig.device.printed().len(), 1);
        assert_eq!(batch_jobs(&rig.manager).await.len(), 2);
        drop(r);
        rig.manager.clone().shutdown().await.ok();
    }
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    assert_eq!(rig.manager.held_jobs().await.unwrap().len(), 2);
    let store = CoreStore::new(&rig.manager);
    let host = CoreRunnerHost::new(&rig.manager);
    let b = store
        .load_unfinished(&BatchConfig::default())
        .await
        .unwrap()
        .remove(0);
    let mut r = Runner::recover(store, host, b.setup, b.recovered)
        .await
        .unwrap();
    r.drive().await.unwrap();
    assert!(r.is_finished(), "{:?}", r.state());
    let open_jobs: Vec<_> = rig
        .manager
        .jobs(JobFilter {
            limit: 50,
            ..Default::default()
        })
        .await
        .unwrap()
        .into_iter()
        .filter(|j| !j.state.is_terminal())
        .map(|j| (j.state, j.pause_reason))
        .collect();
    assert!(
        open_jobs.is_empty(),
        "no chunk job left in core: {open_jobs:?}"
    );
    assert_eq!(rig.device.printed().len(), 0);
}

/// A chunk job that had not started at a restart is held by core: nothing prints until a
/// person resumes the batch, and that resume releases it.
#[tokio::test(start_paused = true)]
async fn a_chunk_held_at_a_restart_prints_only_after_resume() {
    let dir = tempfile::tempdir().unwrap();
    let id;
    {
        let rig = open_faulty(
            dir.path(),
            Emulator::Zpl,
            PROFILE_ZPL,
            zpl(),
            vec![reyin_sim::Fault::PaperOutAfterLabels(1)],
        )
        .await;
        let p = plan(&rig, spec_of(records(&benign(3)), &rig.printer, 1, 1)).await;
        let (bid, store, host) = start(&rig, &p).await;
        id = bid.clone();
        let mut r = runner(&bid, &p, store, host);
        // Window 2: chunks 1 and 2 reach core, and the paper runs out after the first label.
        r.drive().await.unwrap();
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(rig.device.printed().len(), 1);
        let jobs = batch_jobs(&rig.manager).await;
        assert_eq!(jobs.len(), 2, "two chunks in core: {jobs:?}");
        drop(r);
        rig.manager.clone().shutdown().await.ok();
    }
    // Restart with the paper loaded.
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let store = CoreStore::new(&rig.manager);
    let host = CoreRunnerHost::new(&rig.manager);
    let b = store
        .load_unfinished(&BatchConfig::default())
        .await
        .unwrap()
        .remove(0);
    assert_eq!(b.id, id);
    let mut r = Runner::recover(store, host, b.setup, b.recovered)
        .await
        .unwrap();
    assert_eq!(r.state(), BatchState::Paused);
    for _ in 0..5 {
        r.drive().await.unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert_eq!(rig.device.printed().len(), 0, "nothing prints by itself");
    r.resume().await.unwrap();
    run_to_end(&mut r).await;
    assert_eq!(r.state(), BatchState::Completed);
    assert_eq!(rig.device.printed().len(), 2, "rows 2 and 3, once each");
}

// ---- crashes and restart (BAT-51, BAT-53) --------------------------------------------------

/// Fails the n-th call (counting every store and host call), before or after its effect,
/// and every call after it: the process is gone.
struct Crash {
    left: AtomicU32,
    after: bool,
    dead: std::sync::atomic::AtomicBool,
}

impl Crash {
    fn new(n: u32, after: bool) -> Arc<Self> {
        Arc::new(Self {
            left: AtomicU32::new(n),
            after,
            dead: false.into(),
        })
    }
    fn gone() -> Error {
        Error::new(ErrorCode::EInternal, "crash")
    }
    /// `Some(before)`: this call is the crash point.
    fn tick(&self) -> Result<bool, Error> {
        if self.dead.load(Ordering::SeqCst) {
            return Err(Self::gone());
        }
        if self.left.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.dead.store(true, Ordering::SeqCst);
            if self.after {
                return Ok(true);
            }
            return Err(Self::gone());
        }
        Ok(false)
    }
}

struct CrashStore {
    inner: CoreStore,
    crash: Arc<Crash>,
}

impl CrashStore {
    fn out<T>(&self, hit: bool, r: Result<T, BatchError>) -> Result<T, BatchError> {
        let r = r?;
        if hit {
            return Err(Crash::gone().into());
        }
        Ok(r)
    }
}

impl RunnerStore for CrashStore {
    async fn set_state(
        &self,
        b: &BatchId,
        s: BatchState,
        r: Option<&BatchPauseReason>,
    ) -> Result<(), BatchError> {
        let hit = self.crash.tick()?;
        self.out(hit, self.inner.set_state(b, s, r).await)
    }
    async fn queue_chunk(&self, b: &BatchId, n: u32, rows: &[u32]) -> Result<(), BatchError> {
        let hit = self.crash.tick()?;
        self.out(hit, self.inner.queue_chunk(b, n, rows).await)
    }
    async fn attach_job(&self, b: &BatchId, n: u32, j: &JobId) -> Result<(), BatchError> {
        let hit = self.crash.tick()?;
        self.out(hit, self.inner.attach_job(b, n, j).await)
    }
    async fn mark_rows(&self, b: &BatchId, u: &[RowUpdate]) -> Result<(), BatchError> {
        let hit = self.crash.tick()?;
        self.out(hit, self.inner.mark_rows(b, u).await)
    }
}

struct CrashHost {
    inner: CoreRunnerHost,
    crash: Arc<Crash>,
}

impl RunnerHost for CrashHost {
    async fn submit_chunk(&self, c: &ChunkSubmission<'_>) -> Result<JobId, Error> {
        let hit = self.crash.tick()?;
        let r = self.inner.submit_chunk(c).await?;
        if hit {
            return Err(Crash::gone());
        }
        Ok(r)
    }
    async fn find_chunk_job(&self, b: &BatchId, n: u32) -> Result<Option<JobId>, Error> {
        self.crash.tick()?;
        self.inner.find_chunk_job(b, n).await
    }
    async fn job_snapshot(&self, j: &JobId) -> Result<JobSnapshot, Error> {
        self.crash.tick()?;
        self.inner.job_snapshot(j).await
    }
    async fn cancel_job(&self, j: &JobId) -> Result<(), Error> {
        self.crash.tick()?;
        self.inner.cancel_job(j).await
    }
}

/// One crash run. Returns whether the crash point was reached.
async fn crash_run(point: u32, after: bool) -> bool {
    let dir = tempfile::tempdir().unwrap();
    let (id, pages1, reached);
    {
        let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
        let p = plan(&rig, spec_of(records(&benign(4)), &rig.printer, 1, 2)).await;
        let (bid, store, host) = start(&rig, &p).await;
        id = bid.clone();
        let crash = Crash::new(point, after);
        let setup = RunnerSetup::from_plan(bid.clone(), &p, &BatchConfig::default());
        let mut r = Runner::new(
            CrashStore {
                inner: store,
                crash: Arc::clone(&crash),
            },
            CrashHost {
                inner: host,
                crash: Arc::clone(&crash),
            },
            setup,
            p.chunks().to_vec(),
            BatchState::Running,
        )
        .unwrap();
        let mut finished = false;
        for _ in 0..60 {
            match r.drive().await {
                Ok(_) if r.is_finished() => {
                    finished = true;
                    break;
                }
                Ok(_) => tokio::time::sleep(Duration::from_millis(10)).await,
                Err(_) => break,
            }
        }
        reached = crash.dead.load(Ordering::SeqCst);
        if finished {
            assert!(!reached);
            return false;
        }
        drop(r);
        // The print engine keeps working after the batch layer died: let its jobs end.
        for _ in 0..300 {
            let jobs = rig
                .manager
                .jobs(JobFilter {
                    limit: 50,
                    ..Default::default()
                })
                .await
                .unwrap();
            if jobs.iter().all(|j| j.state.is_terminal()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        pages1 = rig.device.printed().len();
        rig.manager.clone().shutdown().await.ok();
    }
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let store = CoreStore::new(&rig.manager);
    let host = CoreRunnerHost::new(&rig.manager);
    let mut loaded = store
        .load_unfinished(&BatchConfig::default())
        .await
        .unwrap();
    if loaded.is_empty() {
        // The crash came after the batch had completed in the journal.
        let info = store.log().info(id.as_str()).await.unwrap();
        assert_eq!(info.state, reyin_core::batch_log::BatchState::Completed);
        assert_eq!(pages1, 4);
        return true;
    }
    assert_eq!(loaded.len(), 1, "point {point} after={after}");
    let b = loaded.remove(0);
    assert_eq!(b.id, id);
    let mut r = Runner::recover(store, host, b.setup, b.recovered)
        .await
        .unwrap();
    // A restart never prints by itself: it waits for a person.
    if !r.is_finished() {
        assert_eq!(r.state(), BatchState::Paused, "point {point} after={after}");
        assert_eq!(r.pause_reason(), Some(&BatchPauseReason::Restart));
        r.drive().await.unwrap();
        assert_eq!(rig.device.printed().len(), 0, "recovery printed by itself");
        r.resume().await.unwrap();
    }
    run_to_end(&mut r).await;
    assert_eq!(
        r.state(),
        BatchState::Completed,
        "point {point} after={after}"
    );
    assert!(r.rows().all(|(_, s)| s == RowState::Printed));
    // No label twice, none lost.
    assert_eq!(
        pages1 + rig.device.printed().len(),
        4,
        "point {point} after={after}"
    );
    let jobs = batch_jobs(&rig.manager).await;
    assert_eq!(jobs.len(), 2, "one job per chunk: {jobs:?}");
    true
}

#[tokio::test(start_paused = true)]
async fn crash_at_every_point_never_prints_twice() {
    let mut reached_any = 0;
    for point in 1..=60 {
        let before = crash_run(point, false).await;
        let after = crash_run(point, true).await;
        if before {
            reached_any += 1;
        }
        if !before && !after {
            break;
        }
    }
    assert!(reached_any >= 8, "the sweep reached {reached_any} points");
}

// ---- pause reasons survive a restart ------------------------------------------------------

async fn pause_survives_a_restart(reason: BatchPauseReason) {
    let dir = tempfile::tempdir().unwrap();
    let id;
    {
        let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
        let p = plan(&rig, spec_of(records(&benign(2)), &rig.printer, 1, 1)).await;
        let (bid, store, _host) = start(&rig, &p).await;
        id = bid.clone();
        // Stop the batch the way the runner does (too many chunk failures, a shutdown).
        store
            .set_state(&bid, BatchState::Paused, Some(&reason))
            .await
            .unwrap();
        rig.manager.clone().shutdown().await.ok();
    }
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let store = CoreStore::new(&rig.manager);
    let mut loaded = store
        .load_unfinished(&BatchConfig::default())
        .await
        .unwrap();
    let b = loaded.remove(0);
    assert_eq!(b.id, id);
    assert_eq!(b.recovered.pause_reason, Some(reason.clone()));
    let mut r = Runner::recover(
        store,
        CoreRunnerHost::new(&rig.manager),
        b.setup,
        b.recovered,
    )
    .await
    .unwrap();
    assert_eq!(r.state(), BatchState::Paused);
    assert_eq!(r.pause_reason(), Some(&reason));
    // Nothing is sent while it is paused.
    r.drive().await.unwrap();
    assert_eq!(rig.device.printed().len(), 0);
}

#[tokio::test(start_paused = true)]
async fn error_and_shutdown_pauses_survive_a_restart() {
    pause_survives_a_restart(BatchPauseReason::Error).await;
    pause_survives_a_restart(BatchPauseReason::Shutdown).await;
}

// ---- chunk re-check (BAT-75) --------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn chunk_with_unproven_label_count_is_refused() {
    // A stored copies value that differs from the planned chunk is a refusal before core.
    let dir = tempfile::tempdir().unwrap();
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let p = plan(&rig, spec_of(records(&benign(2)), &rig.printer, 3, 5)).await;
    let (id, store, host) = start(&rig, &p).await;
    // Prime the host with a different plan (copies 1). The host checks the plan against the
    // journal before using it and refuses (`E_BATCH_STATE`); even without that check, its
    // stored copies would disagree with the chunk the runner sends.
    let other = plan(&rig, spec_of(records(&benign(2)), &rig.printer, 1, 5)).await;
    host.prime(&id, &other);
    let mut r = runner(&id, &p, store, host);
    run_to_end(&mut r).await;
    assert_eq!(rig.device.printed().len(), 0);
    assert!(
        r.rows()
            .all(|(_, s)| s == RowState::Failed(ErrorCode::EBatchState))
    );
}

/// A host that hands the real host a chunk whose copies differ from what the plan stored: the
/// case the primed-plan check cannot catch, because the journal and the plan agree.
struct Tampered(CoreRunnerHost);

impl RunnerHost for Tampered {
    async fn submit_chunk(&self, chunk: &ChunkSubmission<'_>) -> Result<JobId, Error> {
        let more: Vec<u32> = chunk.row_copies.iter().map(|c| c + 1).collect();
        let mut c = chunk.clone();
        c.row_copies = &more;
        c.labels += more.len() as u32;
        self.0.submit_chunk(&c).await
    }
    async fn find_chunk_job(&self, b: &BatchId, n: u32) -> Result<Option<JobId>, Error> {
        self.0.find_chunk_job(b, n).await
    }
    async fn job_snapshot(&self, j: &JobId) -> Result<JobSnapshot, Error> {
        self.0.job_snapshot(j).await
    }
    async fn cancel_job(&self, j: &JobId) -> Result<(), Error> {
        self.0.cancel_job(j).await
    }
}

#[tokio::test(start_paused = true)]
async fn host_refuses_a_chunk_whose_copies_differ_from_the_stored_records() {
    // The host copies-mismatch guard itself (`submit_chunk`): the stored copies of a row are
    // authoritative, a chunk that asks for another number is refused before core sees it.
    let dir = tempfile::tempdir().unwrap();
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let p = plan(&rig, spec_of(records(&benign(3)), &rig.printer, 2, 5)).await;
    let (id, store, host) = start(&rig, &p).await;

    let setup = RunnerSetup::from_plan(id.clone(), &p, &BatchConfig::default());
    let mut r = Runner::new(
        store,
        Tampered(host),
        setup,
        p.chunks().to_vec(),
        BatchState::Running,
    )
    .unwrap();
    run_to_end(&mut r).await;
    assert_eq!(rig.device.printed().len(), 0, "nothing reached the printer");
    // The guard's own code, not a state or a count error from further down the path.
    assert!(
        r.rows()
            .all(|(_, s)| s == RowState::Failed(ErrorCode::EInvalidDocument)),
        "{:?}",
        r.rows().collect::<Vec<_>>()
    );
    assert!(
        batch_jobs(&rig.manager).await.is_empty(),
        "no core job exists"
    );
}

#[tokio::test(start_paused = true)]
async fn job_origin_is_the_batch_and_chunk() {
    let dir = tempfile::tempdir().unwrap();
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let p = plan(&rig, spec_of(records(&benign(3)), &rig.printer, 1, 2)).await;
    let (id, store, host) = start(&rig, &p).await;
    let mut r = runner(&id, &p, store, host);
    run_to_end(&mut r).await;
    let jobs = batch_jobs(&rig.manager).await;
    assert_eq!(
        jobs,
        vec![(id.to_string(), 1), (id.to_string(), 2)],
        "{jobs:?}"
    );
    let _ = JobState::Completed;
}

/// The default host is not a person's host (BAT-78 gate). The positive case needs a person's
/// start, which only the entry-point crates and core's own tests can mint (the
/// `reyin-local-origin` mint test), so it is not tested here.
#[tokio::test(start_paused = true)]
async fn core_runner_host_new_is_not_a_person_host() {
    let dir = tempfile::tempdir().unwrap();
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    assert!(!CoreRunnerHost::new(&rig.manager).is_local_user());
}
