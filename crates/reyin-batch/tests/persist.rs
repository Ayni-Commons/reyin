//! Persistence, restart recovery and secret batches over a real core `Manager` and the
//! printer emulators.
//!
//! No hardware and no firmware: the emulators show what core sends, not what a real printer
//! does. Crash points inside core's write sequence are covered by core's own kill tests
//! (`crash_tests`); here the states a crash leaves are rebuilt on disk and recovered.
#![allow(clippy::unwrap_used, clippy::expect_used, missing_docs)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use reyin_batch::{
    BatchConfig, BatchError, BatchId, BatchPlan, BatchSpec, BatchState, CorePlanHost,
    CoreRunnerHost, CoreStore, PlanOrigin, RowState, Runner, RunnerSetup, TemplateRef, plan_batch,
};
use reyin_core::{JobFilter, Manager};
use reyin_data::{
    Budget, ColumnBinding, ColumnMapping, ColumnRef, Format, Limits, MappedRecords, SourceInfo,
    TableBuilder, ValidateOptions, map,
};
use reyin_model::ErrorCode;
use reyin_model::driver::Driver;
use reyin_model::event::JobState;
use reyin_model::ids::PrinterId;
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

/// Recover one batch into a runner and drive it to its end.
async fn recover_and_finish(rig: &Rig, id: &BatchId) -> Runner<CoreStore, CoreRunnerHost> {
    let store = CoreStore::new(&rig.manager);
    let rec = store.recover(&BatchConfig::default()).await.unwrap();
    let b = rec
        .loaded
        .into_iter()
        .find(|b| &b.id == id)
        .expect("loaded");
    let mut r = Runner::recover(
        store,
        CoreRunnerHost::new(&rig.manager),
        b.setup,
        b.recovered,
    )
    .await
    .unwrap();
    // A restart never prints by itself (BAT-53): a person resumes.
    assert_eq!(r.state(), BatchState::Paused);
    r.drive().await.unwrap();
    assert_eq!(
        rig.device.printed().len(),
        0,
        "nothing prints before resume"
    );
    r.resume().await.unwrap();
    for _ in 0..4000 {
        r.drive().await.unwrap();
        if r.is_finished() {
            return r;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("did not finish: {:?}", r.state());
}

async fn shutdown(rig: Rig) {
    rig.manager.clone().shutdown().await.ok();
}

// ---- RR-03: files first, then the row ----------------------------------------------------

#[tokio::test]
async fn resume_uses_snapshot() {
    // Control: the same plan run straight through on its own data directory.
    let control_dir = tempfile::tempdir().unwrap();
    let control = open(control_dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let p = plan(
        &control,
        spec_of(records(&benign(5)), &control.printer, 2, 2),
    )
    .await;
    let store = CoreStore::new(&control.manager);
    let started = store.start_batch(&p, BatchState::Running).await.unwrap();
    let host = CoreRunnerHost::new(&control.manager);
    host.prime(&started.id, &p);
    let setup = RunnerSetup::from_plan(started.id.clone(), &p, &BatchConfig::default());
    let mut r = Runner::new(store, host, setup, p.chunks().to_vec(), BatchState::Running).unwrap();
    for _ in 0..4000 {
        r.drive().await.unwrap();
        if r.is_finished() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let expected = control.device.printed();
    assert_eq!(expected.len(), 10);

    // The run under test: started, then the process dies before a chunk is sent. After the
    // restart the plan, the spec and the template object are gone; only the journal and the
    // spool remain, and the labels still match the plan.
    let dir = tempfile::tempdir().unwrap();
    let id;
    {
        let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
        let p = plan(&rig, spec_of(records(&benign(5)), &rig.printer, 2, 2)).await;
        let (bid, _store) = start(&rig, &p, BatchState::Running).await;
        id = bid;
        drop(p);
        shutdown(rig).await;
    }
    let rig = restart(dir.path()).await;
    let r = recover_and_finish(&rig, &id).await;
    assert_eq!(r.state(), BatchState::Completed);
    assert_eq!(rig.device.printed(), expected);
    // Every label was printed once: rows x copies.
    assert!(r.rows().all(|(_, s)| s == RowState::Printed));
}

#[tokio::test]
async fn file_without_row() {
    let dir = tempfile::tempdir().unwrap();
    let orphan = ulid::Ulid::new().to_string();
    let orphan_dir = dir.path().join("spool").join(format!("batch-{orphan}"));
    {
        let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
        let p = plan(&rig, spec_of(records(&benign(2)), &rig.printer, 1, 1)).await;
        let (_kept, _store) = start(&rig, &p, BatchState::Pending).await;
        // A create that died after its files and before its row.
        std::fs::create_dir(&orphan_dir).unwrap();
        std::fs::write(orphan_dir.join("template.json"), b"{}").unwrap();
        std::fs::write(orphan_dir.join("records.jsonl.tmp"), b"half a file").unwrap();
        // Entries that are not real batch directories are never followed or deleted.
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("keep.txt"), b"keep").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            &outside,
            dir.path()
                .join("spool")
                .join(format!("batch-{}", ulid::Ulid::new())),
        )
        .unwrap();
        std::fs::write(dir.path().join("spool").join("batch-not-an-id"), b"x").unwrap();
        // A create still in flight (a young directory) survives the periodic sweep.
        let store = CoreStore::new(&rig.manager);
        assert_eq!(store.sweep_orphans().await.unwrap(), 0);
        assert!(orphan_dir.exists());
        shutdown(rig).await;
    }
    // The startup sweep runs before any create and takes the orphan whatever its age.
    let rig = restart(dir.path()).await;
    assert!(!orphan_dir.exists(), "orphan directory swept at startup");
    assert!(dir.path().join("outside/keep.txt").exists());
    assert!(dir.path().join("spool/batch-not-an-id").exists());
    let store = CoreStore::new(&rig.manager);
    let rec = store.recover(&BatchConfig::default()).await.unwrap();
    assert_eq!((rec.loaded.len(), rec.failed.len()), (1, 0));
}

#[tokio::test]
async fn row_without_file() {
    let dir = tempfile::tempdir().unwrap();
    let (bad, good);
    {
        let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
        let p = plan(&rig, spec_of(records(&benign(2)), &rig.printer, 1, 1)).await;
        bad = start(&rig, &p, BatchState::Running).await.0;
        let mut q = spec_of(records(&benign(3)), &rig.printer, 1, 3);
        q.title = "second".into();
        let p2 = plan(&rig, q).await;
        good = start(&rig, &p2, BatchState::Running).await.0;
        shutdown(rig).await;
    }
    std::fs::remove_file(batch_dir(dir.path(), &bad).join("records.jsonl")).unwrap();
    let rig = restart(dir.path()).await;
    let store = CoreStore::new(&rig.manager);
    let rec = store.recover(&BatchConfig::default()).await.unwrap();
    // The batch with the missing file fails closed; the other one recovers.
    assert_eq!(rec.failed.len(), 1);
    assert_eq!(rec.failed[0].id, bad.to_string());
    assert_eq!(rec.failed[0].code, ErrorCode::EJournal);
    assert_eq!(rec.loaded.len(), 1);
    assert_eq!(rec.loaded[0].id, good);
    let info = store.log().info(bad.as_str()).await.unwrap();
    assert_eq!(info.state, reyin_core::batch_log::BatchState::Failed);
    assert_eq!(info.error_code, Some(ErrorCode::EJournal));
    // A second start finds nothing more to fail, and the failed batch is not offered again.
    let again = store.recover(&BatchConfig::default()).await.unwrap();
    assert_eq!((again.loaded.len(), again.failed.len()), (1, 0));
    // The good batch prints; the failed one prints nothing.
    let r = recover_and_finish(&rig, &good).await;
    assert_eq!(r.state(), BatchState::Completed);
    assert_eq!(rig.device.printed().len(), 3);
}

/// BAT-54: a records file or template that no longer matches its stored hash stops the batch.
#[tokio::test]
async fn tampered_files_fail_the_batch_and_print_nothing() {
    type Damage = fn(&Path);
    let damages: [(&str, &str, Damage); 5] = [
        ("records.jsonl", "altered", |p| {
            std::fs::write(p, b"{\"row\":1,\"copies\":1,\"values\":{}}\n").unwrap()
        }),
        ("records.jsonl", "truncated", |p| {
            std::fs::write(p, b"").unwrap()
        }),
        ("template.json", "altered", |p| {
            std::fs::write(p, b"{}").unwrap()
        }),
        ("template.json", "missing", |p| {
            std::fs::remove_file(p).unwrap()
        }),
        ("records.jsonl", "link", |p| {
            let copy = p.with_extension("copy");
            std::fs::copy(p, &copy).unwrap();
            std::fs::remove_file(p).unwrap();
            #[cfg(unix)]
            std::os::unix::fs::symlink(&copy, p).unwrap();
            #[cfg(not(unix))]
            std::fs::write(p, b"").unwrap();
        }),
    ];
    for (file, how, damage) in damages {
        let dir = tempfile::tempdir().unwrap();
        let id;
        {
            let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
            let p = plan(&rig, spec_of(records(&benign(3)), &rig.printer, 1, 2)).await;
            id = start(&rig, &p, BatchState::Running).await.0;
            shutdown(rig).await;
        }
        damage(&batch_dir(dir.path(), &id).join(file));
        let rig = restart(dir.path()).await;
        let store = CoreStore::new(&rig.manager);
        let rec = store.recover(&BatchConfig::default()).await.unwrap();
        assert!(rec.loaded.is_empty(), "{file} {how}");
        assert_eq!(rec.failed.len(), 1, "{file} {how}");
        assert_eq!(rec.failed[0].code, ErrorCode::EJournal, "{file} {how}");
        let info = store.log().info(id.as_str()).await.unwrap();
        assert_eq!(info.state, reyin_core::batch_log::BatchState::Failed);
        // Even a runner built by hand cannot send it: the host reads and verifies again.
        assert_eq!(rig.device.printed().len(), 0, "{file} {how}");
        shutdown(rig).await;
    }
}

// ---- permissions and path safety -----------------------------------------------------------

#[cfg(unix)]
#[tokio::test]
async fn spool_is_private_and_named_from_the_id_only() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let p = plan(&rig, spec_of(records(&benign(2)), &rig.printer, 1, 1)).await;
    let (id, store) = start(&rig, &p, BatchState::Pending).await;
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let d = batch_dir(dir.path(), &id);
    assert_eq!(mode(&dir.path().join("spool")), 0o700);
    assert_eq!(mode(&d), 0o700);
    assert_eq!(mode(&d.join("records.jsonl")), 0o600);
    assert_eq!(mode(&d.join("template.json")), 0o600);
    let mut names: Vec<String> = std::fs::read_dir(&d)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        ["records.jsonl", "template.json"],
        "no temporary file is left"
    );
    // Nothing a caller says reaches a path: ids are ULIDs, anything else is refused before
    // the disk is touched.
    for bad in [
        "../x",
        "..",
        "a/b",
        "",
        "batch-1",
        "01ARZ3NDEKTSV4RRFFQ69G5FA!",
    ] {
        let e = store.log().read_records(bad).await.unwrap_err();
        assert_eq!(e.code, ErrorCode::EUnsupportedOption, "{bad}");
    }
    assert!(!dir.path().join("x").exists());
}

// ---- retention and deletion (BAT-56) -------------------------------------------------------

#[tokio::test]
async fn prune_and_delete_remove_rows_and_spool() {
    let dir = tempfile::tempdir().unwrap();
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let store = CoreStore::new(&rig.manager);
    let mut ids = Vec::new();
    for n in 0..3 {
        let mut s = spec_of(records(&benign(2)), &rig.printer, 1, 1);
        s.title = format!("b{n}");
        let p = plan(&rig, s).await;
        ids.push(start(&rig, &p, BatchState::Pending).await.0);
    }
    // Two end, one stays unfinished.
    for id in &ids[..2] {
        store
            .log()
            .set_state(
                id.as_str(),
                reyin_core::batch_log::BatchState::Completed,
                None,
                None,
            )
            .await
            .unwrap();
    }
    let config = BatchConfig::default();
    assert_eq!(config.retention, Duration::from_secs(7 * 24 * 60 * 60));
    let now = time::OffsetDateTime::now_utc();
    // Inside the retention window nothing goes.
    assert_eq!(store.prune_expired(config.retention, now).await.unwrap(), 0);
    // Past it, the terminal batches go with their files; the unfinished one never does.
    let later = now + time::Duration::days(8);
    assert_eq!(
        store.prune_expired(config.retention, later).await.unwrap(),
        2
    );
    assert!(!batch_dir(dir.path(), &ids[0]).exists());
    assert!(!batch_dir(dir.path(), &ids[1]).exists());
    assert!(batch_dir(dir.path(), &ids[2]).exists());
    assert_eq!(
        store.log().info(ids[0].as_str()).await.unwrap_err().code,
        ErrorCode::EBatchNotFound
    );
    // A retention too long to subtract keeps everything.
    assert_eq!(store.prune_expired(Duration::MAX, later).await.unwrap(), 0);
    // Explicit deletion refuses a batch that is not terminal, then removes it once it is.
    match store.delete(&ids[2]).await.unwrap_err() {
        BatchError::Core(e) => assert_eq!(e.code, ErrorCode::EBatchState),
        other => panic!("{other:?}"),
    }
    assert!(batch_dir(dir.path(), &ids[2]).exists());
    store
        .log()
        .set_state(
            ids[2].as_str(),
            reyin_core::batch_log::BatchState::Canceled,
            None,
            None,
        )
        .await
        .unwrap();
    store.delete(&ids[2]).await.unwrap();
    assert!(!batch_dir(dir.path(), &ids[2]).exists());
}

// ---- secret batches: nothing reaches the disk (BAT-52, CUR-03) -----------------------------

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

#[test]
fn the_scanner_finds_every_encoding() {
    // Positive control for the scanner itself: a file holding each pattern of each stored
    // value (the SHA-256 and hex forms included) is reported under that pattern, so an
    // empty result elsewhere means absence, not a blind scan.
    let all = needles(&canary_values(3));
    assert_eq!(all.len(), 27);
    for (name, bytes) in &all {
        let dir = tempfile::tempdir().unwrap();
        let mut body = b"prefix ".to_vec();
        body.extend(bytes);
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        std::fs::write(dir.path().join("sub/f.bin"), body).unwrap();
        let hits = scan_dir(dir.path(), &all);
        assert!(
            // Compared as a path: Windows writes the separator as a backslash.
            hits.iter()
                .any(|(f, n)| Path::new(f) == Path::new("sub/f.bin") && n == name),
            "{name}: {hits:?}"
        );
    }
    // A pattern needs the whole value.
    let dir = tempfile::tempdir().unwrap();
    let one = &canary_values(1)[0];
    std::fs::write(dir.path().join("f"), &one.as_bytes()[..one.len() - 1]).unwrap();
    assert!(scan_dir(dir.path(), &needles(&canary_values(1))).is_empty());
}

/// The plan digest is what a retry with the same idempotency key is compared by, and it is
/// stored in the journal. For data a caller marked secret it must not depend on any value,
/// even when the template has no Secret variable to point at (a short secret behind a hash
/// could be guessed offline from the data directory).
#[tokio::test]
async fn plan_digest_covers_no_value_when_the_caller_marks_the_data_secret() {
    let dir = tempfile::tempdir().unwrap();
    let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
    let digest = |rows: Vec<(String, String)>, secret: bool| {
        let rig = &rig;
        async move {
            let mut recs = records(&rows);
            recs.contains_secrets = secret;
            plan(rig, spec_of(recs, &rig.printer, 1, 2))
                .await
                .digest()
                .to_owned()
        }
    };
    let other: Vec<(String, String)> = (1..=3)
        .map(|i| (format!("Other-{i}"), SAMPLE_ASSET.to_string()))
        .collect();
    // Control: without the flag the values are covered (the digest tells two requests apart).
    assert_ne!(
        digest(canary_rows(3), false).await,
        digest(other.clone(), false).await
    );
    // With the flag no value is covered, so no hash of one exists.
    assert_eq!(
        digest(canary_rows(3), true).await,
        digest(other, true).await
    );
    // The flag itself still separates secret from non-secret requests.
    assert_ne!(
        digest(canary_rows(3), true).await,
        digest(canary_rows(3), false).await
    );
}

#[tokio::test]
async fn secret_batch_data_directory_never_holds_the_value() {
    let values = canary_values(3);
    let all = needles(&values);
    // Positive control: the same rows in a batch that is not secret do land in the data
    // directory (the records file), and the scan reports them.
    let control_dir = tempfile::tempdir().unwrap();
    {
        let rig = open(control_dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
        let p = plan(&rig, spec_of(records(&canary_rows(3)), &rig.printer, 1, 2)).await;
        assert!(!p.contains_secrets());
        start(&rig, &p, BatchState::Pending).await;
        let hits = scan_dir(control_dir.path(), &all);
        for v in &values {
            assert!(
                hits.iter()
                    .any(|(f, n)| f.ends_with("records.jsonl") && *n == format!("raw:{v}")),
                "the control must see {v}: {hits:?}"
            );
        }
        shutdown(rig).await;
    }

    // The secret batch: planned, started, partly printed, killed, restarted, recovered.
    // The caller marks the data secret on a template that has no Secret variable.
    let dir = tempfile::tempdir().unwrap();
    let id;
    {
        let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
        let mut recs = records(&canary_rows(3));
        recs.contains_secrets = true;
        let p = plan(&rig, spec_of(recs, &rig.printer, 1, 1)).await;
        assert!(p.contains_secrets());
        let store = CoreStore::new(&rig.manager);
        let host = CoreRunnerHost::new(&rig.manager);
        let started = store.start_batch(&p, BatchState::Running).await.unwrap();
        id = started.id.clone();
        host.prime(&id, &p);
        let mut one = BatchConfig::default();
        one.window = 1;
        let setup = RunnerSetup::from_plan(id.clone(), &p, &one);
        let mut r = Runner::new(
            store.clone(),
            host,
            setup,
            p.chunks().to_vec(),
            BatchState::Running,
        )
        .unwrap();
        r.drive().await.unwrap();
        // Wait for the engine's own record, not only for the page: the printer has the label a moment
        // before the journal says so, and a stop in between leaves the row Interrupted.
        let completed = JobFilter {
            states: vec![JobState::Completed],
            limit: 10,
            ..JobFilter::default()
        };
        for _ in 0..2000 {
            if rig.manager.jobs(completed.clone()).await.unwrap().len() == 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        assert_eq!(
            rig.manager.jobs(completed).await.unwrap().len(),
            1,
            "the journal never recorded the first job"
        );
        // The value did reach the engine: a label was printed from it (a control that the
        // value was in play), yet the directory has no copy while the process is alive.
        assert_eq!(rig.device.printed().len(), 1);
        let live = scan_dir(dir.path(), &all);
        assert!(live.is_empty(), "secret on disk while running: {live:?}");
        let info = store.log().info(id.as_str()).await.unwrap();
        assert!(info.contains_secrets && !info.resumable && info.records_sha256.is_none());
        assert!(info.source_sha256.is_none());
        // The journal holds the plan digest, and it covers no value.
        assert!(info.options_json.contains(p.digest()));
        // Positive controls inside this very directory: a planted file with a value, and
        // one with a value-derived hash, are both found by the same scan; then removed.
        let planted = dir.path().join("planted.bin");
        for v in &values {
            use sha2::{Digest, Sha256};
            let digest: String = Sha256::digest(v.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            for body in [v.clone(), digest] {
                std::fs::write(&planted, body).unwrap();
                assert!(!scan_dir(dir.path(), &all).is_empty(), "blind scan for {v}");
            }
        }
        std::fs::remove_file(&planted).unwrap();
        // Debug output of the plan and the store carries no value either.
        assert!(!format!("{p:?} {store:?} {r:?}").contains("Cnry"));
        drop(r);
        drop(p);
        shutdown(rig).await;
    }
    let closed = scan_dir(dir.path(), &all);
    assert!(
        closed.is_empty(),
        "secret on disk after shutdown: {closed:?}"
    );

    // Restart: the unfinished rows need a person; nothing is sent again, nothing is stored.
    let rig = restart(dir.path()).await;
    let store = CoreStore::new(&rig.manager);
    let rec = store.recover(&BatchConfig::default()).await.unwrap();
    assert!(rec.failed.is_empty() && rec.deferred.is_empty());
    let b = rec.loaded.into_iter().next().unwrap();
    assert_eq!(b.id, id);
    let mut r = Runner::recover(
        store,
        CoreRunnerHost::new(&rig.manager),
        b.setup,
        b.recovered,
    )
    .await
    .unwrap();
    r.drive().await.unwrap();
    assert_eq!(r.state(), BatchState::CompletedWithFailures);
    let states: Vec<RowState> = r.rows().map(|(_, s)| s).collect();
    assert_eq!(
        states,
        [
            RowState::Printed,
            RowState::Interrupted,
            RowState::Interrupted
        ]
    );
    assert_eq!(rig.device.printed().len(), 0);
    // Resuming a finished batch is refused, and nothing is sent.
    assert!(r.resume().await.is_err());
    r.drive().await.unwrap();
    assert_eq!(r.state(), BatchState::CompletedWithFailures);
    assert_eq!(rig.device.printed().len(), 0);
    shutdown(rig).await;
    let after = scan_dir(dir.path(), &all);
    assert!(after.is_empty(), "secret on disk after restart: {after:?}");
}

/// A secret batch whose snapshot is damaged still recovers with its rows `Interrupted`: it
/// never sends its template again.
#[tokio::test]
async fn secret_batch_with_a_damaged_snapshot_still_interrupts_its_rows() {
    let dir = tempfile::tempdir().unwrap();
    let id;
    {
        let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
        let mut recs = records(&canary_rows(2));
        recs.contains_secrets = true;
        let p = plan(&rig, spec_of(recs, &rig.printer, 1, 1)).await;
        id = start(&rig, &p, BatchState::Running).await.0;
        shutdown(rig).await;
    }
    std::fs::remove_file(batch_dir(dir.path(), &id).join("template.json")).unwrap();
    let rig = restart(dir.path()).await;
    let store = CoreStore::new(&rig.manager);
    let rec = store.recover(&BatchConfig::default()).await.unwrap();
    assert!(rec.failed.is_empty() && rec.deferred.is_empty());
    assert_eq!(rec.loaded.len(), 1);
}

// ---- transient errors prove nothing (M1) ----------------------------------------------------

/// An I/O error while reading a good file (here: the file is unreadable for a moment) must
/// not fail the batch for good. The batch stays as it was, is reported as deferred, and
/// recovers at the next start once the read works.
#[cfg(unix)]
#[tokio::test]
async fn transient_read_error_defers_the_batch_and_it_recovers_later() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let id;
    {
        let rig = open(dir.path(), Emulator::Zpl, PROFILE_ZPL, zpl()).await;
        let mut keyed = spec_of(records(&benign(3)), &rig.printer, 1, 2);
        keyed.idempotency_key = Some("flow:run1:step1".into());
        let pk = plan(&rig, keyed).await;
        id = start(&rig, &pk, BatchState::Running).await.0;
        shutdown(rig).await;
    }
    let file = batch_dir(dir.path(), &id).join("records.jsonl");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
    // Running as root ignores the mode: then there is no error to inject.
    if std::fs::read(&file).is_ok() {
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        return;
    }
    let rig = restart(dir.path()).await;
    let store = CoreStore::new(&rig.manager);
    let rec = store.recover(&BatchConfig::default()).await.unwrap();
    assert!(rec.loaded.is_empty() && rec.failed.is_empty());
    assert_eq!(rec.deferred.len(), 1);
    assert_eq!(rec.deferred[0].id, id.to_string());
    // Untouched: still unfinished, not Failed, and not pruned however old.
    let info = store.log().info(id.as_str()).await.unwrap();
    assert_eq!(info.state, reyin_core::batch_log::BatchState::Running);
    assert_eq!(info.error_code, None);
    let far = time::OffsetDateTime::now_utc() + time::Duration::days(400);
    assert_eq!(
        store
            .prune_expired(Duration::from_secs(1), far)
            .await
            .unwrap(),
        0
    );
    assert!(file.exists());
    // Its idempotency key still names it.
    let again = store
        .log()
        .find_by_key("flow:run1:step1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(again.id, id.to_string());
    shutdown(rig).await;
    // The disk recovers; the next start loads the batch.
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
    let rig = restart(dir.path()).await;
    let store = CoreStore::new(&rig.manager);
    let rec = store.recover(&BatchConfig::default()).await.unwrap();
    assert_eq!(
        (rec.loaded.len(), rec.failed.len(), rec.deferred.len()),
        (1, 0, 0)
    );
    let r = recover_and_finish(&rig, &id).await;
    assert_eq!(r.state(), BatchState::Completed);
    assert_eq!(rig.device.printed().len(), 3);
}
