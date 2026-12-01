//! Retry, retention and deletion over a real core `Manager` and the printer emulators.
//!
//! No hardware and no firmware: the emulators show what core sends, not what a real printer
//! does. A restart is a shutdown of the manager and a new one on the same data directory.
#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use reyin_batch::{
    BatchConfig, BatchError, BatchId, BatchPlan, BatchSpec, BatchState, ChunkSubmission,
    CorePlanHost, CoreRunnerHost, CoreStore, JobSnapshot, PlanOrigin, ResumeFrom, RetryOptions,
    RetryRow, RetryScope, RowState, Runner, RunnerHost, RunnerSetup, RunnerStore, TemplateRef,
    plan_batch,
};
use reyin_core::{JobFilter, JobOrigin, Manager};
use reyin_data::{
    Budget, ColumnBinding, ColumnMapping, ColumnRef, Format, Limits, MappedRecords, SourceInfo,
    TableBuilder, ValidateOptions, map,
};
use reyin_model::Error;
use reyin_model::ErrorCode;
use reyin_model::driver::Driver;
use reyin_model::ids::{JobId, PrinterId};
use reyin_model::label::LabelDocument;
use reyin_sim::{Emulator, SimDevice, SimProvider};
use reyin_templates::Engine;

const SAMPLE_ASSET: &str = "NB-2026-014";
const PROFILE_ZPL: &str = "zebra-zd421-203";

struct Rig {
    manager: Manager,
    device: SimDevice,
    printer: PrinterId,
}

async fn open(dir: &Path, emulator: Emulator, profile: &str, driver: Arc<dyn Driver>) -> Rig {
    let provider = SimProvider::new();
    let device = SimDevice::new(emulator, profile, "wiring");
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

/// The built-in asset tag on 40 mm stock without its wide barcode (a 44 mm symbol does not
/// fit the head of a 300 dpi Brother, so preflight refuses it), and with the owner line
/// clipped at its frame so a long hostile value cannot run into the QR code, which would
/// fail the symbol check at print time (a layout limit of the sample template, not an
/// injection).
fn template() -> LabelDocument {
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

async fn start(rig: &Rig, plan: &BatchPlan, state: BatchState) -> (BatchId, CoreStore) {
    let store = CoreStore::new(&rig.manager);
    let started = store.start_batch(plan, state).await.unwrap();
    assert!(started.created);
    (started.id, store)
}

async fn restart(dir: &Path) -> Rig {
    open(dir, Emulator::Zpl, PROFILE_ZPL, zpl()).await
}

fn batch_dir(dir: &Path, id: &BatchId) -> PathBuf {
    dir.join("spool").join(format!("batch-{id}"))
}

async fn shutdown(rig: Rig) {
    rig.manager.clone().shutdown().await.ok();
}

const CANARY: &str = "Cnry-9f3b7d21-Zq8!";

/// Every byte pattern a stored copy of one of `values` could take: raw, JSON-escaped, hex,
/// base64, UTF-16 and the SHA-256 of it (the digest a data directory must not hold either).
/// The patterns are built from the values the rows actually hold, one set per value.
fn needles(values: &[String]) -> Vec<(String, Vec<u8>)> {
    use sha2::{Digest, Sha256};
    fn hex(b: &[u8], upper: bool) -> Vec<u8> {
        b.iter()
            .flat_map(|x| {
                if upper {
                    format!("{x:02X}")
                } else {
                    format!("{x:02x}")
                }
                .into_bytes()
            })
            .collect()
    }
    let mut out = Vec::new();
    for v in values {
        let utf16: Vec<u8> = v.encode_utf16().flat_map(u16::to_le_bytes).collect();
        let utf16be: Vec<u8> = v.encode_utf16().flat_map(u16::to_be_bytes).collect();
        let digest = Sha256::digest(v.as_bytes());
        let json = serde_json::to_string(v).unwrap();
        out.extend(
            [
                ("raw", v.as_bytes().to_vec()),
                ("json", json.trim_matches('"').as_bytes().to_vec()),
                ("hex", hex(v.as_bytes(), false)),
                ("HEX", hex(v.as_bytes(), true)),
                ("base64", base64(v.as_bytes()).into_bytes()),
                ("utf16le", utf16),
                ("utf16be", utf16be),
                ("sha256", hex(&digest, false)),
                ("SHA256", hex(&digest, true)),
            ]
            .map(|(n, b)| (format!("{n}:{v}"), b)),
        );
    }
    out
}

fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16)
            | (u32::from(*c.get(1).unwrap_or(&0)) << 8)
            | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Every file under `dir` (the spool, the journal, its write-ahead log, temporary files),
/// as `(relative path, pattern name)` for each pattern found.
fn scan_dir(dir: &Path, needles: &[(String, Vec<u8>)]) -> Vec<(String, String)> {
    fn walk(
        root: &Path,
        dir: &Path,
        needles: &[(String, Vec<u8>)],
        hits: &mut Vec<(String, String)>,
    ) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if e.file_type().unwrap().is_dir() {
                walk(root, &p, needles, hits);
            } else if let Ok(bytes) = std::fs::read(&p) {
                for (name, n) in needles {
                    if bytes.windows(n.len()).any(|w| w == n.as_slice()) {
                        hits.push((
                            p.strip_prefix(root).unwrap().display().to_string(),
                            name.clone(),
                        ));
                    }
                }
            }
        }
    }
    let mut hits = Vec::new();
    walk(dir, dir, needles, &mut hits);
    hits
}

/// The values the secret rows hold: the patterns are built from exactly these.
fn canary_values(n: usize) -> Vec<String> {
    (1..=n).map(|i| format!("{CANARY}-{i}")).collect()
}

fn canary_rows(n: usize) -> Vec<(String, String)> {
    canary_values(n)
        .into_iter()
        .map(|v| (v, SAMPLE_ASSET.to_string()))
        .collect()
}

// ---- helpers for the runs below ------------------------------------------------------------

/// Refuses one chunk number while `on` is set; everything else goes to the real host.
struct Refuse {
    inner: CoreRunnerHost,
    chunk: u32,
    on: Arc<AtomicBool>,
}

impl RunnerHost for Refuse {
    async fn submit_chunk(&self, c: &ChunkSubmission<'_>) -> Result<JobId, Error> {
        if c.chunk_no == self.chunk && self.on.load(Ordering::SeqCst) {
            return Err(Error::new(ErrorCode::EInvalidDocument, "refused"));
        }
        self.inner.submit_chunk(c).await
    }
    async fn find_chunk_job(&self, b: &BatchId, n: u32) -> Result<Option<JobId>, Error> {
        self.inner.find_chunk_job(b, n).await
    }
    async fn job_snapshot(&self, j: &JobId) -> Result<JobSnapshot, Error> {
        self.inner.job_snapshot(j).await
    }
    async fn cancel_job(&self, j: &JobId) -> Result<(), Error> {
        self.inner.cancel_job(j).await
    }
    async fn resume_job(&self, j: &JobId, from: ResumeFrom) -> Result<(), Error> {
        self.inner.resume_job(j, from).await
    }
    async fn retry_rows(&self, b: &BatchId, rows: &[u32]) -> Result<Vec<RetryRow>, Error> {
        self.inner.retry_rows(b, rows).await
    }
}

/// Drive until the batch is finished (or paused, which a test then looks at).
async fn finish<S: RunnerStore, H: RunnerHost>(r: &mut Runner<S, H>) {
    for _ in 0..6000 {
        r.drive().await.unwrap();
        if r.is_finished() || r.state() == BatchState::Paused {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("did not finish: {:?}", r.state());
}

async fn journal_rows(
    store: &CoreStore,
    id: &BatchId,
) -> Vec<reyin_core::batch_log::BatchRowRecord> {
    store
        .log()
        .rows(
            id.as_str(),
            reyin_core::batch_log::RowFilter {
                states: Vec::new(),
                from_row: None,
                limit: 1000,
            },
        )
        .await
        .unwrap()
}

async fn chunks_with_jobs(m: &Manager, id: &BatchId) -> Vec<u32> {
    let mut out: Vec<u32> = m
        .jobs(JobFilter {
            limit: 200,
            ..Default::default()
        })
        .await
        .unwrap()
        .into_iter()
        .filter_map(|j| match j.origin {
            JobOrigin::Batch { batch, chunk } if batch == id.as_str() => Some(chunk),
            _ => None,
        })
        .collect();
    out.sort_unstable();
    out
}

/// A batch of six rows in chunks of two whose chunk 2 is refused: rows 3 and 4 fail.
/// Returns the data directory (the process is shut down) and the batch.
async fn failed_batch() -> (tempfile::TempDir, BatchId) {
    let dir = tempfile::tempdir().unwrap();
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let p = plan(&rig, spec_of(records(&benign(6)), &rig.printer, 1, 2)).await;
    let (id, store) = start(&rig, &p, BatchState::Running).await;
    let mut one = BatchConfig::default();
    one.window = 1;
    let host = Refuse {
        inner: CoreRunnerHost::new(&rig.manager),
        chunk: 2,
        on: Arc::new(AtomicBool::new(true)),
    };
    let setup = RunnerSetup::from_plan(id.clone(), &p, &one);
    let mut r = Runner::new(
        store.clone(),
        host,
        setup,
        p.chunks().to_vec(),
        BatchState::Running,
    )
    .unwrap();
    finish(&mut r).await;
    assert_eq!(r.state(), BatchState::CompletedWithFailures);
    let rows: Vec<RowState> = r.rows().map(|(_, s)| s).collect();
    let failed = RowState::Failed(ErrorCode::EInvalidDocument);
    assert_eq!(
        rows,
        [
            RowState::Printed,
            RowState::Printed,
            failed,
            failed,
            RowState::Printed,
            RowState::Printed
        ]
    );
    assert_eq!(rig.device.printed().len(), 4);
    drop(r);
    shutdown(rig).await;
    (dir, id)
}

/// The retry runner of a stored batch, after a restart.
async fn load(rig: &Rig, id: &BatchId) -> Runner<CoreStore, CoreRunnerHost> {
    let store = CoreStore::new(&rig.manager);
    let b = store.load_batch(id, &BatchConfig::default()).await.unwrap();
    Runner::recover(
        store,
        CoreRunnerHost::new(&rig.manager),
        b.setup,
        b.recovered,
    )
    .await
    .unwrap()
}

// ---- retry over core -----------------------------------------------------------------------

#[tokio::test]
async fn a_finished_batch_is_retried_after_a_restart_and_each_label_prints_once() {
    let (dir, id) = failed_batch().await;
    let rig = restart(dir.path()).await;
    let store = CoreStore::new(&rig.manager);
    // Recovery proper loads only unfinished batches: this one is not among them.
    let rec = store.recover(&BatchConfig::default()).await.unwrap();
    assert!(rec.loaded.iter().all(|b| b.id != id));

    let mut r = load(&rig, &id).await;
    assert_eq!(r.state(), BatchState::CompletedWithFailures);
    assert_eq!(r.counts().failed, 2);
    assert_eq!(rig.device.printed().len(), 0, "loading prints nothing");
    let rep = r.retry_failed(RetryOptions::default()).await.unwrap();
    assert_eq!((rep.retried, rep.exhausted, rep.new_chunks), (2, 0, 1));
    finish(&mut r).await;
    assert_eq!(r.state(), BatchState::Completed);
    assert_eq!(rig.device.printed().len(), 2, "only the two failed labels");

    // The journal: the retried rows are in chunk 4 with one attempt each, and no chunk number
    // was reused; chunk 2 never reached core.
    let rows = journal_rows(&store, &id).await;
    for row in &rows {
        let retried = [3, 4].contains(&row.row_no);
        assert_eq!(row.attempts, u32::from(retried), "row {}", row.row_no);
        assert_eq!(row.state, reyin_core::batch_log::RowState::Printed);
        assert_eq!(
            row.chunk_no,
            Some(if retried {
                4
            } else if row.row_no < 3 {
                1
            } else {
                3
            })
        );
    }
    assert_eq!(store.log().info(id.as_str()).await.unwrap().last_chunk, 4);
    assert_eq!(chunks_with_jobs(&rig.manager, &id).await, [1, 3, 4]);
    shutdown(rig).await;
}

#[tokio::test]
async fn a_retry_chunk_recorded_before_a_crash_is_recovered_and_sent_once() {
    let (dir, id) = failed_batch().await;
    {
        let rig = restart(dir.path()).await;
        let mut r = load(&rig, &id).await;
        r.retry_failed(RetryOptions::default()).await.unwrap();
        // The process dies before anything is sent.
        drop(r);
        assert_eq!(rig.device.printed().len(), 0);
        shutdown(rig).await;
    }
    let rig = restart(dir.path()).await;
    let store = CoreStore::new(&rig.manager);
    let rec = store.recover(&BatchConfig::default()).await.unwrap();
    assert!(rec.failed.is_empty() && rec.deferred.is_empty(), "{rec:?}");
    let b = rec
        .loaded
        .into_iter()
        .find(|b| b.id == id)
        .expect("unfinished");
    let retry_chunks = b.recovered.chunks.iter().filter(|c| c.retry).count();
    assert_eq!(retry_chunks, 1);
    assert_eq!(b.recovered.last_chunk, 4);
    let mut r = Runner::recover(
        store.clone(),
        CoreRunnerHost::new(&rig.manager),
        b.setup,
        b.recovered,
    )
    .await
    .unwrap();
    // A restart never prints by itself; a person resumes.
    assert_eq!(r.state(), BatchState::Paused);
    assert_eq!(r.counts().queued, 2);
    assert_eq!(r.counts().failed, 0);
    assert_eq!(r.attempts(3), Some(1));
    assert_eq!(r.rows().count(), 6);
    r.drive().await.unwrap();
    assert_eq!(rig.device.printed().len(), 0);
    r.resume().await.unwrap();
    finish(&mut r).await;
    assert_eq!(r.state(), BatchState::Completed);
    assert_eq!(rig.device.printed().len(), 2);
    assert_eq!(chunks_with_jobs(&rig.manager, &id).await, [1, 3, 4]);
    shutdown(rig).await;
}

#[tokio::test]
async fn a_load_of_a_damaged_batch_is_refused_and_changes_nothing() {
    let (dir, id) = failed_batch().await;
    let records = batch_dir(dir.path(), &id).join("records.jsonl");
    let mut bytes = std::fs::read(&records).unwrap();
    bytes.push(b' ');
    std::fs::write(&records, bytes).unwrap();
    let rig = restart(dir.path()).await;
    let store = CoreStore::new(&rig.manager);
    let e = store
        .load_batch(&id, &BatchConfig::default())
        .await
        .unwrap_err();
    assert!(matches!(e, BatchError::Store(_)), "{e:?}");
    assert_eq!(
        store.log().info(id.as_str()).await.unwrap().state,
        reyin_core::batch_log::BatchState::CompletedWithFailures
    );
    let unknown = BatchId::new();
    let e = store
        .load_batch(&unknown, &BatchConfig::default())
        .await
        .unwrap_err();
    assert_eq!(e.code(), ErrorCode::EBatchNotFound);
    shutdown(rig).await;
}

// ---- secrets: supplied again, never read from disk -------------------------------------------

#[tokio::test]
async fn a_secret_batch_is_retried_only_with_its_values_supplied_again() {
    let values = canary_values(3);
    let all = needles(&values);
    let dir = tempfile::tempdir().unwrap();
    let id;
    let secret_plan = |rig: &Rig| {
        let rig_printer = rig.printer.clone();
        let manager = rig.manager.clone();
        async move {
            let mut recs = records(&canary_rows(3));
            recs.contains_secrets = true;
            plan_batch(
                &CorePlanHost::new(&manager),
                &Engine::new(),
                spec_of(recs, &rig_printer, 1, 1),
                &BatchConfig::default(),
                PlanOrigin::unattended(),
                &Budget::default(),
            )
            .await
            .unwrap()
        }
    };
    {
        let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
        let p = secret_plan(&rig).await;
        assert!(p.contains_secrets());
        let (bid, store) = start(&rig, &p, BatchState::Running).await;
        id = bid.clone();
        let on = Arc::new(AtomicBool::new(true));
        let inner = CoreRunnerHost::new(&rig.manager);
        inner.prime(&id, &p);
        let host = Refuse {
            inner,
            chunk: 2,
            on: Arc::clone(&on),
        };
        let mut one = BatchConfig::default();
        one.window = 1;
        let setup = RunnerSetup::from_plan(id.clone(), &p, &one);
        let mut r =
            Runner::new(store, host, setup, p.chunks().to_vec(), BatchState::Running).unwrap();
        finish(&mut r).await;
        assert_eq!(r.state(), BatchState::CompletedWithFailures);
        assert_eq!(r.counts().failed, 1);
        drop(r);
        drop(p);
        shutdown(rig).await;
    }
    assert!(scan_dir(dir.path(), &all).is_empty());

    // After the restart the values are gone, and nothing reads them from disk.
    let rig = restart(dir.path()).await;
    let store = CoreStore::new(&rig.manager);
    let mut r = load(&rig, &id).await;
    assert_eq!(r.state(), BatchState::CompletedWithFailures);
    let before = journal_rows(&store, &id).await;
    let e = r.retry_failed(RetryOptions::default()).await.unwrap_err();
    assert!(matches!(e, BatchError::NotResumable), "{e:?}");
    let e = r
        .retry_failed(RetryOptions::with_scope(RetryScope::FailedAndInterrupted))
        .await
        .unwrap_err();
    assert!(matches!(e, BatchError::NotResumable), "{e:?}");
    let after = journal_rows(&store, &id).await;
    assert_eq!(
        before
            .iter()
            .map(|r| (r.row_no, r.attempts, r.chunk_no))
            .collect::<Vec<_>>(),
        after
            .iter()
            .map(|r| (r.row_no, r.attempts, r.chunk_no))
            .collect::<Vec<_>>(),
        "a refused retry writes nothing"
    );
    assert_eq!(store.log().info(id.as_str()).await.unwrap().last_chunk, 3);
    assert_eq!(rig.device.printed().len(), 0);

    // The caller supplies the values again: the same call now works.
    let again = secret_plan(&rig).await;
    let host = CoreRunnerHost::new(&rig.manager);
    host.prime(&id, &again);
    let b = store
        .load_batch(&id, &BatchConfig::default())
        .await
        .unwrap();
    let mut r = Runner::recover(store.clone(), host, b.setup, b.recovered)
        .await
        .unwrap();
    let rep = r.retry_failed(RetryOptions::default()).await.unwrap();
    assert_eq!((rep.retried, rep.new_chunks), (1, 1));
    finish(&mut r).await;
    assert_eq!(r.state(), BatchState::Completed);
    assert_eq!(rig.device.printed().len(), 1);
    drop(r);
    drop(again);
    shutdown(rig).await;
    let closed = scan_dir(dir.path(), &all);
    assert!(closed.is_empty(), "secret on disk: {closed:?}");
}

// ---- retention and deletion ----------------------------------------------------------------

use reyin_core::batch_log::BatchState as JournalState;

async fn batch_in(rig: &Rig, store: &CoreStore, state: JournalState, n: usize) -> BatchId {
    let mut s = spec_of(records(&benign(2)), &rig.printer, 1, 1);
    s.title = format!("b{n}");
    let p = plan(rig, s).await;
    let id = start(rig, &p, BatchState::Pending).await.0;
    store
        .log()
        .set_state(id.as_str(), state, None, None)
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn retention_is_exactly_seven_days_by_default_and_spares_what_is_not_over() {
    let dir = tempfile::tempdir().unwrap();
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let store = CoreStore::new(&rig.manager);
    let config = BatchConfig::default();
    assert_eq!(config.retention, Duration::from_secs(7 * 24 * 60 * 60));

    let terminal = [
        JournalState::Completed,
        JournalState::Canceled,
        JournalState::Failed,
        JournalState::CompletedWithFailures,
    ];
    let live = [
        JournalState::Pending,
        JournalState::Running,
        JournalState::Paused,
        JournalState::Canceling,
    ];
    let mut done = Vec::new();
    let mut open_ids = Vec::new();
    for (n, s) in terminal.into_iter().enumerate() {
        done.push(batch_in(&rig, &store, s, n).await);
    }
    for (n, s) in live.into_iter().enumerate() {
        open_ids.push(batch_in(&rig, &store, s, 10 + n).await);
    }
    let exists = |id: &BatchId| batch_dir(dir.path(), id).exists();
    let day = time::Duration::days(1);
    let week = time::Duration::days(7);
    // The newest change of any batch: the boundaries are measured from it.
    let mut newest = None;
    for id in done.iter().chain(&open_ids) {
        let t = store.log().info(id.as_str()).await.unwrap().updated;
        newest = newest.max(Some(t));
    }
    let newest = newest.unwrap();
    let oldest = {
        let mut o = newest;
        for id in &done {
            o = o.min(store.log().info(id.as_str()).await.unwrap().updated);
        }
        o
    };

    // One second short of the retention, from the newest change: nothing goes.
    assert_eq!(
        store
            .prune(&config, oldest + week - time::Duration::seconds(1))
            .await
            .unwrap(),
        0
    );
    // Exactly the retention after the oldest change: that batch is not yet strictly older.
    assert_eq!(store.prune(&config, oldest + week).await.unwrap(), 0);
    // A moment after, everything terminal that is at least that old goes, and only that.
    let deleted = store
        .prune(&config, newest + week + time::Duration::seconds(1))
        .await
        .unwrap();
    assert_eq!(deleted, done.len());
    for id in &done {
        assert!(!exists(id), "terminal batch left behind");
        assert_eq!(
            store.log().info(id.as_str()).await.unwrap_err().code,
            ErrorCode::EBatchNotFound
        );
    }
    // Far in the future: the batches that are not over are never pruned, however old.
    let far = newest + day * 3650;
    assert_eq!(store.prune(&config, far).await.unwrap(), 0);
    for id in &open_ids {
        assert!(exists(id));
        assert!(store.log().info(id.as_str()).await.is_ok());
    }
    // A shorter retention can be configured, and a longer one than can be subtracted keeps all.
    assert_eq!(store.prune_expired(Duration::MAX, far).await.unwrap(), 0);
    shutdown(rig).await;
}

#[tokio::test]
async fn a_running_batch_cannot_be_deleted_and_a_finished_one_can() {
    let dir = tempfile::tempdir().unwrap();
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let p = plan(&rig, spec_of(records(&benign(4)), &rig.printer, 1, 2)).await;
    let (id, store) = start(&rig, &p, BatchState::Running).await;
    let host = CoreRunnerHost::new(&rig.manager);
    let mut one = BatchConfig::default();
    one.window = 1;
    let setup = RunnerSetup::from_plan(id.clone(), &p, &one);
    let mut r = Runner::new(
        store.clone(),
        host.clone(),
        setup,
        p.chunks().to_vec(),
        BatchState::Running,
    )
    .unwrap();
    r.drive().await.unwrap();
    let refused = |e: BatchError| match e {
        BatchError::Core(e) => assert_eq!(e.code, ErrorCode::EBatchState),
        other => panic!("{other:?}"),
    };
    refused(store.delete(&id).await.unwrap_err());
    r.pause().await.unwrap();
    refused(store.delete(&id).await.unwrap_err());
    r.resume().await.unwrap();
    r.cancel().await.unwrap();
    // Canceling is not over yet either.
    if r.state() == BatchState::Canceling {
        refused(store.delete(&id).await.unwrap_err());
    }
    // Nothing was touched by the refusals.
    assert!(batch_dir(dir.path(), &id).join("records.jsonl").exists());
    assert_eq!(journal_rows(&store, &id).await.len(), 4);
    for _ in 0..1500 {
        r.drive().await.unwrap();
        if r.state() == BatchState::Canceled {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    if r.state() != BatchState::Canceled {
        let rows: Vec<_> = r.rows().collect();
        let jobs = rig
            .manager
            .jobs(JobFilter {
                limit: 50,
                ..Default::default()
            })
            .await
            .unwrap();
        let js: Vec<_> = jobs
            .iter()
            .map(|j| (j.origin.clone(), j.state, j.labels_confirmed))
            .collect();
        panic!(
            "stuck {:?} rows {rows:?} jobs {js:?} pr {:?}",
            r.state(),
            r.pause_reason()
        );
    }
    assert_eq!(r.state(), BatchState::Canceled);
    host.forget(&id);
    store.delete(&id).await.unwrap();
    assert!(!batch_dir(dir.path(), &id).exists());
    assert_eq!(
        store.log().info(id.as_str()).await.unwrap_err().code,
        ErrorCode::EBatchNotFound
    );

    // A batch that finished with failures can be deleted too (terminal until retried).
    let mut s = spec_of(records(&benign(2)), &rig.printer, 1, 2);
    s.title = "other".into();
    let q = plan(&rig, s).await;
    let (other, store) = start(&rig, &q, BatchState::Pending).await;
    store
        .log()
        .set_state(
            other.as_str(),
            JournalState::CompletedWithFailures,
            None,
            None,
        )
        .await
        .unwrap();
    store.delete(&other).await.unwrap();
    assert!(!batch_dir(dir.path(), &other).exists());
    // An unknown batch is not found.
    let e = store.delete(&BatchId::new()).await.unwrap_err();
    assert_eq!(e.code(), ErrorCode::EBatchNotFound);
    shutdown(rig).await;
}

// ---- a secret batch refuses values of another plan -----------------------------------------

async fn secret_plan_with(
    rig: &Rig,
    rows: Vec<(String, String)>,
    printer: &PrinterId,
    copies: u32,
    tweak: impl FnOnce(&mut BatchSpec),
) -> BatchPlan {
    let mut recs = records(&rows);
    recs.contains_secrets = true;
    let mut spec = spec_of(recs, printer, copies, 1);
    tweak(&mut spec);
    plan(rig, spec).await
}

#[tokio::test]
async fn a_secret_batch_refuses_the_values_of_a_different_plan() {
    let values = canary_values(3);
    let all = needles(&values);
    let dir = tempfile::tempdir().unwrap();
    let id;
    {
        let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
        let p = secret_plan_with(&rig, canary_rows(3), &rig.printer, 1, |_| {}).await;
        let (bid, store) = start(&rig, &p, BatchState::Running).await;
        id = bid.clone();
        let inner = CoreRunnerHost::new(&rig.manager);
        inner.prime(&id, &p);
        let host = Refuse {
            inner,
            chunk: 2,
            on: Arc::new(AtomicBool::new(true)),
        };
        let mut one = BatchConfig::default();
        one.window = 1;
        let setup = RunnerSetup::from_plan(id.clone(), &p, &one);
        let mut r =
            Runner::new(store, host, setup, p.chunks().to_vec(), BatchState::Running).unwrap();
        finish(&mut r).await;
        assert_eq!(r.state(), BatchState::CompletedWithFailures);
        drop(r);
        drop(p);
        shutdown(rig).await;
    }
    let rig = restart(dir.path()).await;
    let store = CoreStore::new(&rig.manager);

    // A second printer of the same kind.
    let device = SimDevice::new(Emulator::Zpl, PROFILE_ZPL, "other");
    let provider_address = reyin_model::transport::DeviceAddress {
        kind: reyin_model::transport::TransportKind::Sim,
        address: device.address(),
    };
    // The restart's provider only knows the first device; adding another is a manual add of an
    // address the sim provider does not know, which is enough to get a different printer id.
    let other_printer = rig
        .manager
        .add_manual(provider_address, PROFILE_ZPL)
        .await
        .map(|i| i.id)
        .unwrap_or_else(|_| PrinterId("other-printer".into()));

    let mut wrong_template = None;
    let mut doc = serde_json::to_value(template()).unwrap();
    doc["media"]["size"]["width"] = 41000.into();
    wrong_template.replace(serde_json::from_value::<LabelDocument>(doc).unwrap());

    let variants: Vec<(&str, BatchPlan)> = vec![
        (
            "printer",
            secret_plan_with(&rig, canary_rows(3), &other_printer, 1, |_| {}).await,
        ),
        (
            "template",
            secret_plan_with(&rig, canary_rows(3), &rig.printer, 1, |s| {
                s.template = TemplateRef::Document(Box::new(wrong_template.take().unwrap()));
            })
            .await,
        ),
        (
            "rows",
            secret_plan_with(&rig, canary_rows(4), &rig.printer, 1, |_| {}).await,
        ),
        (
            "copies",
            secret_plan_with(&rig, canary_rows(3), &rig.printer, 2, |_| {}).await,
        ),
    ];
    let before = journal_rows(&store, &id).await;
    for (what, p) in &variants {
        let host = CoreRunnerHost::new(&rig.manager);
        host.prime(&id, p);
        let b = store
            .load_batch(&id, &BatchConfig::default())
            .await
            .unwrap();
        let mut r = Runner::recover(store.clone(), host.clone(), b.setup, b.recovered)
            .await
            .unwrap();
        let e = r
            .retry_failed(RetryOptions::default())
            .await
            .expect_err(what);
        assert!(matches!(e, BatchError::NotResumable), "{what}: {e:?}");
        assert_eq!(e.code(), ErrorCode::EUnsupportedOption);
        // The refused values are not kept, and nothing was written or printed.
        let again = r.retry_failed(RetryOptions::default()).await.unwrap_err();
        assert!(matches!(again, BatchError::NotResumable), "{what}");
        let after = journal_rows(&store, &id).await;
        assert_eq!(
            before
                .iter()
                .map(|r| (r.row_no, r.attempts, r.chunk_no))
                .collect::<Vec<_>>(),
            after
                .iter()
                .map(|r| (r.row_no, r.attempts, r.chunk_no))
                .collect::<Vec<_>>(),
            "{what}"
        );
        assert_eq!(
            store.log().info(id.as_str()).await.unwrap().last_chunk,
            3,
            "{what}"
        );
        assert_eq!(rig.device.printed().len(), 0, "{what}");
    }
    drop(variants);
    // The plan that matches goes through.
    let good = secret_plan_with(&rig, canary_rows(3), &rig.printer, 1, |_| {}).await;
    let host = CoreRunnerHost::new(&rig.manager);
    host.prime(&id, &good);
    let b = store
        .load_batch(&id, &BatchConfig::default())
        .await
        .unwrap();
    let mut r = Runner::recover(store.clone(), host, b.setup, b.recovered)
        .await
        .unwrap();
    assert_eq!(
        r.retry_failed(RetryOptions::default())
            .await
            .unwrap()
            .retried,
        1
    );
    finish(&mut r).await;
    assert_eq!(r.state(), BatchState::Completed);
    drop(r);
    drop(good);
    shutdown(rig).await;
    assert!(scan_dir(dir.path(), &all).is_empty());
}
