//! Journal schema v4 (batch printing): the batch log, the batch job
//! origin, counter peeking, the queue order and the `untrusted_values` gate,
//! each against a simulated printer.
#![allow(clippy::unwrap_used)]

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use reyin_core::batch_log::{
    BatchKind, BatchLog, BatchState, NewBatch, NewRow, RecordsBlob, RowFilter, RowState, RowUpdate,
    TemplateBlob,
};
use reyin_core::{
    Document, DocumentFormat, ErrorCode, JobFilter, JobOrigin, JobState, Manager, MediaSize,
    PrintOptions, QueueItem, SubmitRequest, Um,
};
use reyin_driver_zpl::ZplDriver;
use reyin_model::driver::Driver;
use reyin_model::ids::PrinterId;
use reyin_sim::{Emulator, SimDevice, SimProvider};
use time::OffsetDateTime;

struct Rig {
    manager: Manager,
    printer: PrinterId,
    dir: tempfile::TempDir,
}

async fn manager_in(dir: &Path, driver: Arc<dyn Driver>) -> Manager {
    let provider = SimProvider::new();
    provider.add(SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "SN1"));
    Manager::builder()
        .data_dir(dir)
        .driver(driver)
        .transport(Arc::new(provider))
        .poll_intervals(Duration::from_secs(3600), Duration::from_secs(3600))
        .build()
        .await
        .unwrap()
}

async fn rig_with(driver: Arc<dyn Driver>) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager_in(dir.path(), driver).await;
    let found = manager.discover(Duration::from_millis(50)).await.unwrap();
    assert_eq!(found.len(), 1);
    Rig {
        printer: found[0].id.clone(),
        manager,
        dir,
    }
}

/// The default rig vouches for its driver: batch jobs are untrusted by rule and need
/// an `automation_safe` driver.
async fn rig() -> Rig {
    rig_with(Arc::new(VouchedZpl(ZplDriver))).await
}

/// A rig whose driver has not passed any corpus (`automation_safe` is false).
async fn unsafe_rig() -> Rig {
    rig_with(Arc::new(UnvouchedZpl(ZplDriver))).await
}

fn journal_path(rig: &Rig) -> std::path::PathBuf {
    rig.dir.path().join("journal.sqlite")
}

fn batch_dir(dir: &Path, id: &str) -> std::path::PathBuf {
    dir.join("spool").join(format!("batch-{id}"))
}

fn new_id() -> String {
    ulid::Ulid::new().to_string()
}

fn batch(id: &str, printer: &PrinterId, key: Option<&str>) -> NewBatch {
    NewBatch {
        id: id.into(),
        title: "Shipping labels".into(),
        kind: BatchKind::Batch,
        template_id: Some("tpl-1".into()),
        printer: printer.clone(),
        state: BatchState::Running,
        pause_reason: None,
        chunk_size: 500,
        copies: 1,
        render_time: OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap(),
        options_json: r#"{"title":"Shipping labels","reprintSafe":false}"#.into(),
        idempotency_key: key.map(str::to_owned),
        label_total: 6,
        source_sha256: Some("a".repeat(64)),
        mapping_sha256: Some("b".repeat(64)),
        resumable: true,
        contains_secrets: false,
        queue_seq: None,
    }
}

fn rows(n: u32) -> Vec<NewRow> {
    (1..=n)
        .map(|row_no| NewRow {
            row_no,
            state: RowState::Pending,
            error_code: None,
            skip_reason: None,
            source_line: Some(u64::from(row_no) + 1),
            issue_kind: None,
            member: None,
            group_no: None,
        })
        .collect()
}

fn records() -> RecordsBlob {
    RecordsBlob(Bytes::from_static(
        b"{\"name\":\"Ada\"}\n{\"name\":\"Bob\"}\n",
    ))
}

fn template() -> TemplateBlob {
    TemplateBlob(Bytes::from_static(b"{\"schemaVersion\":1}"))
}

async fn create(log: &BatchLog, id: &str, printer: &PrinterId, n: u32) {
    log.create(
        batch(id, printer, None),
        rows(n),
        Some(records()),
        template(),
    )
    .await
    .unwrap();
}

fn png() -> Vec<u8> {
    reyin_fixtures::input("gradient_400x300.png")
}

fn label_options() -> PrintOptions {
    PrintOptions {
        media_size: Some(MediaSize {
            width: Um::from_mm(100),
            length: Some(Um::from_mm(150)),
        }),
        ..Default::default()
    }
}

fn request(origin: JobOrigin) -> SubmitRequest {
    // Batch values are external data: core refuses a batch job without the flag.
    let untrusted_values = matches!(origin, JobOrigin::Batch { .. });
    SubmitRequest {
        document: Document::Bytes {
            format: DocumentFormat::Png,
            data: png().into(),
        },
        options: label_options(),
        title: "chunk".into(),
        origin,
        hold: true,
        reprint_safe: false,
        contains_secrets: false,
        render_time: None,
        untrusted_values,
        value_source: Default::default(),
    }
}

async fn submit_chunk(rig: &Rig, id: &str, chunk: u32) -> reyin_core::Job {
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    printer
        .submit_with(request(JobOrigin::Batch {
            batch: id.into(),
            chunk,
        }))
        .await
        .unwrap()
}

// ---- create, files and hashes ------------------------------------------------

#[tokio::test(start_paused = true)]
async fn batch_log_atomic_create() {
    let rig = rig().await;
    let log = rig.manager.batch_log();
    let id = new_id();
    create(&log, &id, &rig.printer, 3).await;

    let info = log.info(&id).await.unwrap();
    assert_eq!(info.id, id);
    assert_eq!(info.state, BatchState::Running);
    assert_eq!(info.kind, BatchKind::Batch);
    assert_eq!(info.row_total, 3);
    assert_eq!(info.counts.pending, 3);
    assert!(info.resumable);
    assert_eq!(info.template_sha256.len(), 64);
    assert_eq!(info.records_sha256.as_deref().map(str::len), Some(64));
    assert_eq!(log.read_template(&id).await.unwrap(), template().0);
    assert_eq!(log.read_records(&id).await.unwrap(), records().0);

    let listed = log.rows(&id, RowFilter::default()).await.unwrap();
    assert_eq!(
        listed.iter().map(|r| r.row_no).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
    assert_eq!(listed[1].source_line, Some(3));
    assert!(listed.iter().all(|r| r.state == RowState::Pending));
    assert_eq!(log.load_unfinished().await.unwrap().len(), 1);

    // The same id again is refused and leaves the first batch and its files alone.
    let err = log
        .create(
            batch(&id, &rig.printer, None),
            rows(1),
            Some(records()),
            template(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::EBatchState);
    assert_eq!(log.read_records(&id).await.unwrap(), records().0);
    assert_eq!(log.info(&id).await.unwrap().row_total, 3);

    // An unknown batch and a malformed id.
    assert_eq!(
        log.info(&new_id()).await.unwrap_err().code,
        ErrorCode::EBatchNotFound
    );
    assert_eq!(
        log.info("../../etc").await.unwrap_err().code,
        ErrorCode::EUnsupportedOption
    );
}

#[tokio::test(start_paused = true)]
async fn batch_log_failed_create_leaves_no_files() {
    let rig = rig().await;
    let log = rig.manager.batch_log();
    let first = new_id();
    log.create(
        batch(&first, &rig.printer, Some("key-1")),
        rows(2),
        Some(records()),
        template(),
    )
    .await
    .unwrap();

    // The key is taken.
    let second = new_id();
    let err = log
        .create(
            batch(&second, &rig.printer, Some("key-1")),
            rows(2),
            Some(records()),
            template(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::EBatchIdempotencyConflict);
    assert!(!batch_dir(rig.dir.path(), &second).exists());
    assert_eq!(log.find_by_key("key-1").await.unwrap().unwrap().id, first);
    assert!(log.find_by_key("other").await.unwrap().is_none());

    // The printer does not exist.
    let third = new_id();
    let err = log
        .create(
            batch(&third, &PrinterId("nope".into()), None),
            rows(1),
            Some(records()),
            template(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::EPrinterNotFound);
    assert!(!batch_dir(rig.dir.path(), &third).exists());
}

#[tokio::test(start_paused = true)]
async fn batch_log_rejects_invalid_input_before_touching_disk() {
    let rig = rig().await;
    let log = rig.manager.batch_log();
    let spool = rig.dir.path().join("spool");
    let before = std::fs::read_dir(&spool).map(|d| d.count()).unwrap_or(0);
    let id = new_id();
    let mut cases: Vec<(NewBatch, Vec<NewRow>, Option<RecordsBlob>)> = Vec::new();
    // Secrets never reach disk and are not resumable.
    let mut b = batch(&id, &rig.printer, None);
    b.contains_secrets = true;
    cases.push((b, rows(1), Some(records())));
    let mut b = batch(&id, &rig.printer, None);
    b.contains_secrets = true;
    cases.push((b, rows(1), None)); // still resumable = true
    // Records exactly when resumable.
    let mut b = batch(&id, &rig.printer, None);
    b.resumable = false;
    cases.push((b, rows(1), Some(records())));
    // Resumable needs records.
    cases.push((batch(&id, &rig.printer, None), rows(1), None));
    // Duplicate and zero row numbers.
    let mut dup = rows(2);
    dup[1].row_no = 1;
    cases.push((batch(&id, &rig.printer, None), dup, Some(records())));
    let mut zero = rows(1);
    zero[0].row_no = 0;
    cases.push((batch(&id, &rig.printer, None), zero, Some(records())));
    // Bad key, bad options, bad copies, bad digest, bad title.
    for edit in [
        (|b: &mut NewBatch| b.idempotency_key = Some("has space".into())) as fn(&mut NewBatch),
        |b| b.idempotency_key = Some(String::new()),
        |b| b.idempotency_key = Some("k".repeat(129)),
        |b| b.options_json = "[1]".into(),
        |b| b.options_json = "not json".into(),
        |b| b.copies = 0,
        |b| b.chunk_size = 1001,
        |b| b.source_sha256 = Some("ABC".into()),
        |b| b.title = "line\nbreak".into(),
        |b| b.label_total = 1_000_001,
        |b| b.state = BatchState::Completed,
    ] {
        let mut b = batch(&id, &rig.printer, None);
        edit(&mut b);
        cases.push((b, rows(1), Some(records())));
    }
    for (index, (b, r, rec)) in cases.into_iter().enumerate() {
        let err = log.create(b, r, rec, template()).await.unwrap_err();
        assert!(
            matches!(
                err.code,
                ErrorCode::EUnsupportedOption | ErrorCode::EDocumentTooLarge
            ),
            "case {index}: {err}"
        );
    }
    let after = std::fs::read_dir(&spool).map(|d| d.count()).unwrap_or(0);
    assert_eq!(
        before, after,
        "no directory is created for an invalid request"
    );
    assert_eq!(log.load_unfinished().await.unwrap().len(), 0);
}

#[tokio::test(start_paused = true)]
async fn batch_log_secret_batch_stores_no_records() {
    let rig = rig().await;
    let log = rig.manager.batch_log();
    let id = new_id();
    let mut b = batch(&id, &rig.printer, None);
    b.contains_secrets = true;
    b.resumable = false;
    // A digest of the source data is refused for a secret batch (CORE-S1).
    assert_eq!(
        log.create(b.clone(), rows(2), None, template())
            .await
            .unwrap_err()
            .code,
        ErrorCode::EUnsupportedOption
    );
    b.source_sha256 = None;
    log.create(b, rows(2), None, template()).await.unwrap();
    assert!(
        batch_dir(rig.dir.path(), &id)
            .join("template.json")
            .exists()
    );
    assert!(
        !batch_dir(rig.dir.path(), &id)
            .join("records.jsonl")
            .exists()
    );
    let info = log.info(&id).await.unwrap();
    assert!(info.contains_secrets && !info.resumable && info.records_sha256.is_none());
    assert_eq!(
        log.read_records(&id).await.unwrap_err().code,
        ErrorCode::EBatchState
    );
}

#[tokio::test(start_paused = true)]
async fn batch_log_row_without_file() {
    let rig = rig().await;
    let log = rig.manager.batch_log();
    let id = new_id();
    create(&log, &id, &rig.printer, 2).await;
    std::fs::remove_file(batch_dir(rig.dir.path(), &id).join("template.json")).unwrap();
    std::fs::remove_file(batch_dir(rig.dir.path(), &id).join("records.jsonl")).unwrap();
    assert_eq!(
        log.read_template(&id).await.unwrap_err().code,
        ErrorCode::EJournal
    );
    assert_eq!(
        log.read_records(&id).await.unwrap_err().code,
        ErrorCode::EJournal
    );
}

#[tokio::test(start_paused = true)]
async fn batch_log_hash_mismatch() {
    let rig = rig().await;
    let log = rig.manager.batch_log();
    let id = new_id();
    create(&log, &id, &rig.printer, 2).await;
    let dir = batch_dir(rig.dir.path(), &id);
    std::fs::write(dir.join("records.jsonl"), b"{\"name\":\"Mallory\"}\n").unwrap();
    std::fs::write(dir.join("template.json"), b"{\"schemaVersion\":9}").unwrap();
    let err = log.read_records(&id).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::EJournal);
    assert!(err.message.contains("SHA-256"), "{err}");
    assert_eq!(
        log.read_template(&id).await.unwrap_err().code,
        ErrorCode::EJournal
    );
    // A truncated file is a mismatch too, and so is an oversized one.
    std::fs::write(dir.join("records.jsonl"), b"").unwrap();
    assert_eq!(
        log.read_records(&id).await.unwrap_err().code,
        ErrorCode::EJournal
    );
}

#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn batch_files_are_private() {
    use std::os::unix::fs::PermissionsExt as _;
    let rig = rig().await;
    let log = rig.manager.batch_log();
    let id = new_id();
    create(&log, &id, &rig.printer, 1).await;
    let dir = batch_dir(rig.dir.path(), &id);
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&rig.dir.path().join("spool")), 0o700);
    assert_eq!(mode(&dir.join("records.jsonl")), 0o600);
    assert_eq!(mode(&dir.join("template.json")), 0o600);
    assert!(
        !dir.join("records.jsonl.tmp").exists() && !dir.join("template.json.tmp").exists(),
        "no temporary file is left behind"
    );
}

/// A link planted where the records file was is never followed, even when it points at a
/// file with exactly the right bytes (the hash would accept the content).
#[cfg(unix)]
#[tokio::test(start_paused = true)]
async fn batch_files_are_never_read_through_a_link() {
    let rig = rig().await;
    let log = rig.manager.batch_log();
    let id = new_id();
    create(&log, &id, &rig.printer, 2).await;
    let dir = batch_dir(rig.dir.path(), &id);
    let good = log.read_records(&id).await.unwrap();
    let elsewhere = rig.dir.path().join("elsewhere.jsonl");
    std::fs::write(&elsewhere, &good).unwrap();
    std::fs::remove_file(dir.join("records.jsonl")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, dir.join("records.jsonl")).unwrap();
    assert_eq!(
        log.read_records(&id).await.unwrap_err().code,
        ErrorCode::EJournal
    );
    // The whole directory replaced by a link is refused as well.
    let moved = rig.dir.path().join("moved");
    std::fs::rename(&dir, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &dir).unwrap();
    assert_eq!(
        log.read_template(&id).await.unwrap_err().code,
        ErrorCode::EJournal
    );
}

// ---- orphan sweep ------------------------------------------------------------

/// A folder handle that may change the folder's times. Windows opens a folder only with the
/// backup-semantics flag, and changing a time needs write access.
fn open_dir_for_times(dir: &Path) -> std::fs::File {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(dir)
            .unwrap()
    }
    #[cfg(not(windows))]
    std::fs::File::open(dir).unwrap()
}

#[tokio::test(start_paused = true)]
async fn batch_log_sweep_ignores_inflight_create() {
    let rig = rig().await;
    let log = rig.manager.batch_log();
    let known = new_id();
    create(&log, &known, &rig.printer, 1).await;
    let inflight = new_id(); // files written, row not committed yet
    let old = new_id();
    for id in [&inflight, &old] {
        std::fs::create_dir_all(batch_dir(rig.dir.path(), id)).unwrap();
        std::fs::write(batch_dir(rig.dir.path(), id).join("records.jsonl"), b"x").unwrap();
    }
    // Not a batch directory: left alone whatever its age.
    let stray = rig.dir.path().join("spool").join("batch-not-a-ulid");
    std::fs::create_dir_all(&stray).unwrap();
    let two_hours_ago = std::time::SystemTime::now() - Duration::from_secs(2 * 60 * 60);
    for dir in [
        batch_dir(rig.dir.path(), &old),
        batch_dir(rig.dir.path(), &known),
    ] {
        open_dir_for_times(&dir)
            .set_modified(two_hours_ago)
            .unwrap();
    }
    let removed = log.sweep_orphans().await.unwrap();
    assert_eq!(removed, 1, "only the old orphan goes");
    assert!(
        batch_dir(rig.dir.path(), &inflight).exists(),
        "grace period"
    );
    assert!(!batch_dir(rig.dir.path(), &old).exists());
    assert!(
        batch_dir(rig.dir.path(), &known).exists(),
        "a directory with a row is never an orphan, however old"
    );
    assert!(stray.exists());
    // Prune applies the same grace period.
    log.prune(OffsetDateTime::now_utc() + time::Duration::days(1))
        .await
        .unwrap();
    assert!(batch_dir(rig.dir.path(), &inflight).exists());
}

#[tokio::test(start_paused = true)]
async fn batch_log_startup_sweep_removes_orphans_regardless_of_age() {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager_in(dir.path(), Arc::new(VouchedZpl(ZplDriver))).await;
    manager.clone().shutdown().await.unwrap();
    drop(manager);
    let id = new_id();
    std::fs::create_dir_all(batch_dir(dir.path(), &id)).unwrap();
    std::fs::write(batch_dir(dir.path(), &id).join("records.jsonl"), b"x").unwrap();
    let manager = manager_in(dir.path(), Arc::new(VouchedZpl(ZplDriver))).await;
    assert!(
        !batch_dir(dir.path(), &id).exists(),
        "a directory without a row is a crashed create"
    );
    manager.shutdown().await.unwrap();
}

// ---- chunks, jobs and rows -----------------------------------------------------

#[tokio::test(start_paused = true)]
async fn batch_log_chunk_lifecycle() {
    let rig = rig().await;
    let log = rig.manager.batch_log();
    let id = new_id();
    create(&log, &id, &rig.printer, 4).await;

    log.queue_chunk(&id, 1, &[1, 2]).await.unwrap();
    let queued = log
        .rows(
            &id,
            RowFilter {
                states: vec![RowState::Queued],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(queued.len(), 2);
    assert!(
        queued
            .iter()
            .all(|r| r.chunk_no == Some(1) && r.job.is_none())
    );
    assert!(log.job_for_chunk(&id, 1).await.unwrap().is_none());

    // The chunk number is never reused and a queued row cannot be queued twice.
    assert_eq!(
        log.queue_chunk(&id, 1, &[3]).await.unwrap_err().code,
        ErrorCode::EBatchState
    );
    assert_eq!(
        log.queue_chunk(&id, 2, &[2]).await.unwrap_err().code,
        ErrorCode::EBatchState
    );
    assert_eq!(
        log.queue_chunk(&id, 2, &[3, 3]).await.unwrap_err().code,
        ErrorCode::EBatchState
    );
    assert_eq!(
        log.queue_chunk(&id, 2, &[99]).await.unwrap_err().code,
        ErrorCode::EBatchState
    );
    assert_eq!(
        log.queue_chunk(&id, 0, &[3]).await.unwrap_err().code,
        ErrorCode::EUnsupportedOption
    );
    // Rows 3 and 4 were not touched by the refused calls.
    assert_eq!(log.info(&id).await.unwrap().counts.pending, 2);

    // The job must carry exactly this origin.
    let wrong_chunk = submit_chunk(&rig, &id, 2).await;
    assert_eq!(
        log.attach_job(&id, 1, wrong_chunk.id())
            .await
            .unwrap_err()
            .code,
        ErrorCode::EBatchState
    );
    let other_batch = submit_chunk(&rig, &new_id(), 1).await;
    assert_eq!(
        log.attach_job(&id, 1, other_batch.id())
            .await
            .unwrap_err()
            .code,
        ErrorCode::EBatchState
    );
    let api = rig
        .manager
        .printer(&rig.printer)
        .await
        .unwrap()
        .submit_with(request(JobOrigin::Api))
        .await
        .unwrap();
    assert_eq!(
        log.attach_job(&id, 1, api.id()).await.unwrap_err().code,
        ErrorCode::EBatchState
    );

    // The right job attaches; once is enough and twice is harmless.
    let job = submit_chunk(&rig, &id, 1).await;
    assert_eq!(log.job_for_chunk(&id, 1).await.unwrap(), Some(job.id()));
    log.attach_job(&id, 1, job.id()).await.unwrap();
    log.attach_job(&id, 1, job.id()).await.unwrap();
    let attached = log
        .rows(
            &id,
            RowFilter {
                states: vec![RowState::Queued],
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(attached.iter().all(|r| r.job == Some(job.id())));

    // A chunk takes one job: a second job for the same origin is refused at submit.
    let Err(twin) = rig
        .manager
        .printer(&rig.printer)
        .await
        .unwrap()
        .submit_with(request(JobOrigin::Batch {
            batch: id.clone(),
            chunk: 1,
        }))
        .await
    else {
        panic!("a twin job for chunk 1 is refused");
    };
    assert_eq!(twin.code, ErrorCode::EBatchIdempotencyConflict);
    // A chunk with no rows cannot take a job.
    let ghost = submit_chunk(&rig, &id, 7).await;
    assert_eq!(
        log.attach_job(&id, 7, ghost.id()).await.unwrap_err().code,
        ErrorCode::EBatchState
    );
}

#[tokio::test(start_paused = true)]
async fn batch_log_mark_rows_transaction() {
    let rig = rig().await;
    let log = rig.manager.batch_log();
    let id = new_id();
    create(&log, &id, &rig.printer, 5).await;
    let update = |row_no, state| RowUpdate {
        row_no,
        state,
        error_code: None,
        skip_reason: None,
        attempts: None,
    };
    log.queue_chunk(&id, 1, &[1, 2, 3]).await.unwrap();
    log.mark_rows(
        &id,
        &[
            update(1, RowState::Printed),
            RowUpdate {
                row_no: 2,
                state: RowState::Failed,
                error_code: Some(ErrorCode::EMediaEmpty),
                skip_reason: None,
                attempts: Some(1),
            },
            RowUpdate {
                row_no: 4,
                state: RowState::Skipped,
                error_code: Some(ErrorCode::EInvalidDocument),
                skip_reason: Some("invalid".into()),
                attempts: None,
            },
        ],
    )
    .await
    .unwrap();
    let all = log.rows(&id, RowFilter::default()).await.unwrap();
    assert_eq!(all[0].state, RowState::Printed);
    assert_eq!(all[1].state, RowState::Failed);
    assert_eq!(all[1].error_code, Some(ErrorCode::EMediaEmpty));
    assert_eq!(all[1].attempts, 1);
    assert_eq!(all[3].skip_reason.as_deref(), Some("invalid"));
    let counts = log.info(&id).await.unwrap().counts;
    assert_eq!(
        (
            counts.printed,
            counts.failed,
            counts.skipped,
            counts.queued,
            counts.pending
        ),
        (1, 1, 1, 1, 1)
    );

    // One illegal update rolls the whole call back.
    let err = log
        .mark_rows(
            &id,
            &[update(3, RowState::Printed), update(1, RowState::Failed)],
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::EBatchState);
    let row3 = &log
        .rows(
            &id,
            RowFilter {
                from_row: Some(3),
                limit: 1,
                ..Default::default()
            },
        )
        .await
        .unwrap()[0];
    assert_eq!(
        row3.state,
        RowState::Queued,
        "the valid update was rolled back"
    );

    // BAT-03: a row reaches Printed only from Queued, Printing or Interrupted;
    // a pending, failed or skipped row never jumps to Printed.
    for row in [2, 4, 5] {
        assert_eq!(
            log.mark_rows(&id, &[update(row, RowState::Printed)])
                .await
                .unwrap_err()
                .code,
            ErrorCode::EBatchState,
            "row {row}"
        );
    }
    // Printed and Skipped rows never move; re-marking the same state is a no-op.
    for (row, to) in [
        (1, RowState::Pending),
        (1, RowState::Queued),
        (4, RowState::Pending),
        (4, RowState::Queued),
    ] {
        assert_eq!(
            log.mark_rows(&id, &[update(row, to)])
                .await
                .unwrap_err()
                .code,
            ErrorCode::EBatchState
        );
    }
    log.mark_rows(&id, &[update(1, RowState::Printed)])
        .await
        .unwrap();
    assert_eq!(
        log.queue_chunk(&id, 2, &[1]).await.unwrap_err().code,
        ErrorCode::EBatchState,
        "a printed row cannot be queued again"
    );
    // Failed rows can be retried.
    log.queue_chunk(&id, 2, &[2]).await.unwrap();
    assert_eq!(
        log.rows(
            &id,
            RowFilter {
                from_row: Some(2),
                limit: 1,
                ..Default::default()
            }
        )
        .await
        .unwrap()[0]
            .error_code,
        None,
        "a retried row starts clean"
    );

    // Bounds: empty, too many, duplicates, an unknown row.
    assert!(log.mark_rows(&id, &[]).await.is_err());
    let many: Vec<RowUpdate> = (1..=1001).map(|n| update(n, RowState::Pending)).collect();
    assert_eq!(
        log.mark_rows(&id, &many).await.unwrap_err().code,
        ErrorCode::EUnsupportedOption
    );
    assert!(
        log.mark_rows(
            &id,
            &[update(5, RowState::Queued), update(5, RowState::Queued)]
        )
        .await
        .is_err()
    );
    assert_eq!(
        log.mark_rows(&id, &[update(99, RowState::Queued)])
            .await
            .unwrap_err()
            .code,
        ErrorCode::EBatchState
    );
    assert_eq!(
        log.mark_rows(&new_id(), &[update(1, RowState::Printed)])
            .await
            .unwrap_err()
            .code,
        ErrorCode::EBatchNotFound
    );
}

// ---- state, delete and retention ------------------------------------------------

#[tokio::test(start_paused = true)]
async fn batch_log_state_delete_and_prune() {
    let rig = rig().await;
    let log = rig.manager.batch_log();
    let running = new_id();
    let done = new_id();
    let failed = new_id();
    for id in [&running, &done, &failed] {
        create(&log, id, &rig.printer, 2).await;
    }
    log.set_state(&running, BatchState::Paused, Some("restart".into()), None)
        .await
        .unwrap();
    let info = log.info(&running).await.unwrap();
    assert_eq!(info.state, BatchState::Paused);
    assert_eq!(info.pause_reason.as_deref(), Some("restart"));
    log.set_state(&done, BatchState::Completed, None, None)
        .await
        .unwrap();
    log.set_state(&failed, BatchState::Failed, None, Some(ErrorCode::EJournal))
        .await
        .unwrap();
    assert_eq!(
        log.info(&failed).await.unwrap().error_code,
        Some(ErrorCode::EJournal)
    );
    assert_eq!(
        log.set_state(&new_id(), BatchState::Failed, None, None)
            .await
            .unwrap_err()
            .code,
        ErrorCode::EBatchNotFound
    );
    assert_eq!(log.load_unfinished().await.unwrap().len(), 1);

    // Only a terminal batch can be deleted.
    assert_eq!(
        log.delete(&running).await.unwrap_err().code,
        ErrorCode::EBatchState
    );
    assert!(batch_dir(rig.dir.path(), &running).exists());
    log.delete(&failed).await.unwrap();
    assert!(!batch_dir(rig.dir.path(), &failed).exists());
    assert_eq!(
        log.info(&failed).await.unwrap_err().code,
        ErrorCode::EBatchNotFound
    );

    // Prune removes terminal batches past the cutoff, with their files, and
    // keeps the unfinished one however old the cutoff.
    let none = log
        .prune(OffsetDateTime::now_utc() - time::Duration::days(8))
        .await
        .unwrap();
    assert_eq!(none, 0, "too recent to prune");
    let removed = log
        .prune(OffsetDateTime::now_utc() + time::Duration::days(8))
        .await
        .unwrap();
    assert_eq!(removed, 1);
    assert!(!batch_dir(rig.dir.path(), &done).exists());
    assert!(batch_dir(rig.dir.path(), &running).exists());
    assert!(log.info(&running).await.is_ok());
    let rows_left: i64 = rusqlite::Connection::open(journal_path(&rig))
        .unwrap()
        .query_row("SELECT COUNT(*) FROM batch_rows", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows_left, 2, "rows of pruned and deleted batches are gone");
}

#[tokio::test(start_paused = true)]
async fn retention_batch_prune_removes_spool() {
    // The manager prunes batches with jobs on startup (spec CORE-6).
    let dir = tempfile::tempdir().unwrap();
    let id = new_id();
    {
        let manager = manager_in(dir.path(), Arc::new(VouchedZpl(ZplDriver))).await;
        let found = manager.discover(Duration::from_millis(50)).await.unwrap();
        let log = manager.batch_log();
        create(&log, &id, &found[0].id, 1).await;
        log.set_state(&id, BatchState::Completed, None, None)
            .await
            .unwrap();
        manager.shutdown().await.unwrap();
    }
    // Age the batch 8 days in the journal, then reopen.
    let conn = rusqlite::Connection::open(dir.path().join("journal.sqlite")).unwrap();
    conn.execute("UPDATE batches SET updated_at = updated_at - 8 * 86400", [])
        .unwrap();
    drop(conn);
    assert!(batch_dir(dir.path(), &id).exists());
    let manager = manager_in(dir.path(), Arc::new(VouchedZpl(ZplDriver))).await;
    assert!(!batch_dir(dir.path(), &id).exists(), "records file pruned");
    assert_eq!(
        manager.batch_log().info(&id).await.unwrap_err().code,
        ErrorCode::EBatchNotFound
    );
    manager.shutdown().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn forgetting_a_printer_removes_its_batches() {
    let rig = rig().await;
    let log = rig.manager.batch_log();
    let id = new_id();
    create(&log, &id, &rig.printer, 2).await;
    log.queue_chunk(&id, 1, &[1]).await.unwrap();
    let job = submit_chunk(&rig, &id, 1).await;
    log.attach_job(&id, 1, job.id()).await.unwrap();
    rig.manager.forget(&rig.printer).await.unwrap();
    assert_eq!(
        log.info(&id).await.unwrap_err().code,
        ErrorCode::EBatchNotFound
    );
    assert!(!batch_dir(rig.dir.path(), &id).exists());
}

// ---- core recovery does not read the batch tables ---------------------------------

#[tokio::test(start_paused = true)]
async fn recovery_batch_tables_ignored_by_core_recovery() {
    let dir = tempfile::tempdir().unwrap();
    let id = new_id();
    let job_id;
    {
        let manager = manager_in(dir.path(), Arc::new(VouchedZpl(ZplDriver))).await;
        let found = manager.discover(Duration::from_millis(50)).await.unwrap();
        let log = manager.batch_log();
        create(&log, &id, &found[0].id, 3).await;
        log.queue_chunk(&id, 1, &[1, 2]).await.unwrap();
        let printer = manager.printer(&found[0].id).await.unwrap();
        let job = printer
            .submit_with(request(JobOrigin::Batch {
                batch: id.clone(),
                chunk: 1,
            }))
            .await
            .unwrap();
        job_id = job.id();
        // The crash: the job exists, the row has no job id yet, and the job was
        // mid-print (a state that core recovery does act on).
        manager.shutdown().await.unwrap();
    }
    rusqlite::Connection::open(dir.path().join("journal.sqlite"))
        .unwrap()
        .execute(
            "UPDATE jobs SET state = 'processing', pause_reason = NULL WHERE id = ?1",
            [job_id.0.to_string()],
        )
        .unwrap();
    let manager = manager_in(dir.path(), Arc::new(VouchedZpl(ZplDriver))).await;
    let log = manager.batch_log();
    // Core recovery left the batch exactly as it was: no attach, no state change.
    let info = log.info(&id).await.unwrap();
    assert_eq!(info.state, BatchState::Running);
    assert_eq!((info.counts.queued, info.counts.pending), (2, 1));
    let rows = log.rows(&id, RowFilter::default()).await.unwrap();
    assert!(rows.iter().all(|r| r.job.is_none()));
    // The lookup by origin finds the job, so the batch layer would not resubmit.
    assert_eq!(log.job_for_chunk(&id, 1).await.unwrap(), Some(job_id));
    assert_eq!(log.load_unfinished().await.unwrap().len(), 1);
    let job = manager.job(&job_id).await.unwrap().info().await.unwrap();
    // Core recovery paused the interrupted job and touched nothing else.
    assert_eq!(job.state, JobState::Paused);
    assert!(
        job.pause_reason.is_some(),
        "paused for a decision after the restart"
    );
    assert_eq!(
        job.origin,
        JobOrigin::Batch {
            batch: id.clone(),
            chunk: 1
        }
    );
    manager.shutdown().await.unwrap();
}

// ---- batch origin ---------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn journal_batch_origin_persisted() {
    let dir = tempfile::tempdir().unwrap();
    let id = new_id();
    let job_id;
    {
        let manager = manager_in(dir.path(), Arc::new(VouchedZpl(ZplDriver))).await;
        let found = manager.discover(Duration::from_millis(50)).await.unwrap();
        let printer = manager.printer(&found[0].id).await.unwrap();
        let job = printer
            .submit_with(request(JobOrigin::Batch {
                batch: id.clone(),
                chunk: 3,
            }))
            .await
            .unwrap();
        job_id = job.id();
        manager.shutdown().await.unwrap();
    }
    let manager = manager_in(dir.path(), Arc::new(VouchedZpl(ZplDriver))).await;
    let info = manager.job(&job_id).await.unwrap().info().await.unwrap();
    assert_eq!(
        info.origin,
        JobOrigin::Batch {
            batch: id,
            chunk: 3
        }
    );
    let listed = manager.jobs(JobFilter::default()).await.unwrap();
    assert_eq!(listed.len(), 1);
    manager.shutdown().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn journal_batch_origin_columns_match_json() {
    let rig = rig().await;
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    let id = new_id();
    let mut jobs = Vec::new();
    for origin in [
        JobOrigin::Api,
        JobOrigin::Cli,
        JobOrigin::Batch {
            batch: id.clone(),
            chunk: 1,
        },
        JobOrigin::Batch {
            batch: id.clone(),
            chunk: 4_000_000_000,
        },
        JobOrigin::Sync {
            device: "peer".into(),
        },
    ] {
        jobs.push(printer.submit_with(request(origin)).await.unwrap());
    }
    // A later state change rewrites the whole row and must keep the columns.
    jobs[2].release().await.unwrap();
    jobs[2].cancel().await.unwrap();
    let conn = rusqlite::Connection::open(journal_path(&rig)).unwrap();
    let total: i64 = conn
        .query_row("SELECT COUNT(*) FROM jobs", [], |r| r.get(0))
        .unwrap();
    assert_eq!(total, 5);
    // The JSON is the source: both columns equal what the JSON says, for every row.
    let mismatched: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM jobs WHERE
               origin_batch IS NOT json_extract(origin, '$.batch')
               OR origin_chunk IS NOT json_extract(origin, '$.chunk')
               OR (json_extract(origin, '$.kind') = 'batch') != (origin_batch IS NOT NULL)",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(mismatched, 0);
    let (batch_jobs, max_chunk): (i64, i64) = conn
        .query_row(
            "SELECT COUNT(*), MAX(origin_chunk) FROM jobs WHERE origin_batch = ?1",
            [&id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((batch_jobs, max_chunk), (2, 4_000_000_000));
    // The stored origin is exactly the documented JSON.
    let stored: String = conn
        .query_row("SELECT origin FROM jobs WHERE origin_chunk = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&stored).unwrap(),
        serde_json::json!({"kind": "batch", "batch": id, "chunk": 1})
    );
}

#[tokio::test(start_paused = true)]
async fn submit_rejects_malformed_batch_origin() {
    let rig = rig().await;
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    for origin in [
        JobOrigin::Batch {
            batch: "not-a-ulid".into(),
            chunk: 1,
        },
        JobOrigin::Batch {
            batch: new_id().to_lowercase(),
            chunk: 1,
        },
        JobOrigin::Batch {
            batch: new_id(),
            chunk: 0,
        },
    ] {
        let err = printer.submit_with(request(origin)).await.err().unwrap();
        assert_eq!(err.code, ErrorCode::EUnsupportedOption);
    }
    assert!(
        rig.manager
            .jobs(JobFilter::default())
            .await
            .unwrap()
            .is_empty()
    );
}

// ---- peek_counters -----------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn counters_peek_has_no_side_effects() {
    let rig = rig().await;
    let doc = reyin_templates::builtin::get("builtin:asset-tag").unwrap();
    let template_id = doc.id.to_string();
    let record = reyin_templates::builtin::sample("builtin:asset-tag").unwrap();
    let conn = rusqlite::Connection::open(journal_path(&rig)).unwrap();
    let counters = |conn: &rusqlite::Connection| -> Vec<(String, String)> {
        let mut stmt = conn
            .prepare("SELECT template_id, next_json FROM label_counters ORDER BY template_id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    };

    // A template that never printed: empty snapshot, and no row appears.
    let before = rig.manager.peek_counters(&template_id).await.unwrap();
    assert!(before.next.is_empty());
    assert!(counters(&conn).is_empty());

    // Two labels (two copies) advance the journaled counters at submit.
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    let mut req = request(JobOrigin::Api);
    req.document = Document::Label {
        doc: Box::new(doc),
        data: vec![record],
    };
    req.options = PrintOptions {
        copies: Some(2),
        ..Default::default()
    };
    printer.submit_with(req).await.unwrap();
    let stored = counters(&conn);
    assert_eq!(stored.len(), 1);

    // Peek reads exactly what is stored, repeatedly, and changes nothing.
    let first = rig.manager.peek_counters(&template_id).await.unwrap();
    let second = rig.manager.peek_counters(&template_id).await.unwrap();
    assert_eq!(first, second);
    assert!(!first.next.is_empty());
    let expected: std::collections::BTreeMap<String, i64> =
        serde_json::from_str(&stored[0].1).unwrap();
    assert_eq!(first.next, expected);
    assert_eq!(counters(&conn), stored, "peek wrote nothing");
    let again = rig.manager.peek_counters("another-template").await.unwrap();
    assert!(again.next.is_empty());
    assert_eq!(
        counters(&conn),
        stored,
        "peeking an unknown template adds no row"
    );
}

// ---- untrusted values ----------------------------------------------------------------

/// A ZPL driver that vouches for itself, to exercise the allowed path.
struct VouchedZpl(ZplDriver);

impl Driver for VouchedZpl {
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
        profile: &reyin_model::device::DeviceProfile,
    ) -> reyin_model::capabilities::Capabilities {
        self.0.capabilities(profile)
    }
    fn automation_safe(&self) -> bool {
        true
    }
    fn native_copies(&self, profile: &reyin_model::device::DeviceProfile) -> bool {
        self.0.native_copies(profile)
    }
    fn printable_width(
        &self,
        profile: &reyin_model::device::DeviceProfile,
        options: &reyin_model::options::ResolvedOptions,
    ) -> Result<reyin_model::units::Dots, reyin_model::Error> {
        self.0.printable_width(profile, options)
    }
    fn new_job(
        &self,
        profile: &reyin_model::device::DeviceProfile,
        setup: &reyin_model::raster::JobSetup,
    ) -> Result<Box<dyn reyin_model::driver::JobEncoder>, reyin_model::Error> {
        self.0.new_job(profile, setup)
    }
    fn settings_commands(
        &self,
        profile: &reyin_model::device::DeviceProfile,
        options: &reyin_model::options::ResolvedOptions,
        out: &mut Vec<u8>,
    ) -> Result<(), reyin_model::Error> {
        self.0.settings_commands(profile, options, out)
    }
    fn status_query(&self) -> Option<reyin_model::driver::StatusQuery> {
        self.0.status_query()
    }
    fn parse_status(
        &self,
        reply: &[u8],
    ) -> Result<reyin_model::driver::StatusParse, reyin_model::Error> {
        self.0.parse_status(reply)
    }
    fn probe(&self) -> Option<reyin_model::driver::ProbeQuery> {
        self.0.probe()
    }
    fn parse_probe(&self, reply: &[u8]) -> Option<reyin_model::driver::Identity> {
        self.0.parse_probe(reply)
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
    fn validate_options(&self, options: &serde_json::Value) -> Vec<String> {
        self.0.validate_options(options)
    }
    fn calibrate_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.calibrate_commands(out)
    }
    fn identify_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.identify_commands(out)
    }
}

/// A ZPL driver that does not vouch for itself (`automation_safe` is false), whatever the
/// real driver reports: it stands for a driver that has not passed the corpus.
struct UnvouchedZpl(ZplDriver);

impl Driver for UnvouchedZpl {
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
        profile: &reyin_model::device::DeviceProfile,
    ) -> reyin_model::capabilities::Capabilities {
        self.0.capabilities(profile)
    }
    fn automation_safe(&self) -> bool {
        false
    }
    fn native_copies(&self, profile: &reyin_model::device::DeviceProfile) -> bool {
        self.0.native_copies(profile)
    }
    fn printable_width(
        &self,
        profile: &reyin_model::device::DeviceProfile,
        options: &reyin_model::options::ResolvedOptions,
    ) -> Result<reyin_model::units::Dots, reyin_model::Error> {
        self.0.printable_width(profile, options)
    }
    fn new_job(
        &self,
        profile: &reyin_model::device::DeviceProfile,
        setup: &reyin_model::raster::JobSetup,
    ) -> Result<Box<dyn reyin_model::driver::JobEncoder>, reyin_model::Error> {
        self.0.new_job(profile, setup)
    }
    fn settings_commands(
        &self,
        profile: &reyin_model::device::DeviceProfile,
        options: &reyin_model::options::ResolvedOptions,
        out: &mut Vec<u8>,
    ) -> Result<(), reyin_model::Error> {
        self.0.settings_commands(profile, options, out)
    }
    fn status_query(&self) -> Option<reyin_model::driver::StatusQuery> {
        self.0.status_query()
    }
    fn parse_status(
        &self,
        reply: &[u8],
    ) -> Result<reyin_model::driver::StatusParse, reyin_model::Error> {
        self.0.parse_status(reply)
    }
    fn probe(&self) -> Option<reyin_model::driver::ProbeQuery> {
        self.0.probe()
    }
    fn parse_probe(&self, reply: &[u8]) -> Option<reyin_model::driver::Identity> {
        self.0.parse_probe(reply)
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
    fn validate_options(&self, options: &serde_json::Value) -> Vec<String> {
        self.0.validate_options(options)
    }
    fn calibrate_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.calibrate_commands(out)
    }
    fn identify_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.identify_commands(out)
    }
}

fn spool_entries(dir: &Path) -> usize {
    std::fs::read_dir(dir.join("spool"))
        .map(|d| d.count())
        .unwrap_or(0)
}

#[tokio::test(start_paused = true)]
async fn submit_untrusted_unsafe_driver_refused() {
    let rig = unsafe_rig().await;
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    let doc = reyin_templates::builtin::get("builtin:asset-tag").unwrap();
    let record = reyin_templates::builtin::sample("builtin:asset-tag").unwrap();
    // A counter template: a refused job must not advance any counter.
    let mut req = request(JobOrigin::Api);
    req.untrusted_values = true;
    req.document = Document::Label {
        doc: Box::new(doc),
        data: vec![record],
    };
    req.options = PrintOptions::default();
    let err = printer.submit_with(req).await.err().unwrap();
    assert_eq!(err.code, ErrorCode::EUnsupportedOption);
    assert!(err.message.contains("automation_safe"), "{err}");
    // Nothing was written: no job, no spool file, no counter.
    assert!(
        rig.manager
            .jobs(JobFilter::default())
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(spool_entries(rig.dir.path()), 0);
    let conn = rusqlite::Connection::open(journal_path(&rig)).unwrap();
    let counters: i64 = conn
        .query_row("SELECT COUNT(*) FROM label_counters", [], |r| r.get(0))
        .unwrap();
    assert_eq!(counters, 0);
    // The same job with trusted values is accepted.
    let mut ok = request(JobOrigin::Api);
    ok.untrusted_values = false;
    printer.submit_with(ok).await.unwrap();
}

/// CUR-01 / MD-16: a label with a raw printer-command element is refused for
/// untrusted values even on a vouched driver, before any counter, spool file or
/// journal row exists.
#[tokio::test(start_paused = true)]
async fn submit_untrusted_label_with_raw_element_refused() {
    use reyin_model::label::{Element, ElementCommon, GroupElement, RawElement};
    let raw = |id: &str| {
        Element::RawPassthrough(RawElement {
            common: ElementCommon {
                id: id.to_string(),
                frame: reyin_model::geometry::Rect {
                    x: reyin_model::units::Um(0),
                    y: reyin_model::units::Um(0),
                    w: reyin_model::units::Um(1000),
                    h: reyin_model::units::Um(1000),
                },
                rotation: Default::default(),
                locked: false,
                // Hidden: still refused.
                hidden: true,
                print_if: None,
            },
            language: reyin_model::document::Language::Zpl,
            data: "^XA^PQ9999^XZ".to_string(),
        })
    };
    let vouched = rig_with(Arc::new(VouchedZpl(ZplDriver))).await;
    let printer = vouched.manager.printer(&vouched.printer).await.unwrap();
    let record = reyin_templates::builtin::sample("builtin:asset-tag").unwrap();
    // Mode 0: a raw element at the top level; 1: nested in a group; 2: the same
    // document submitted as label JSON bytes (the other entry of the label path).
    for mode in 0..3 {
        let nested = mode == 1;
        let mut doc = reyin_templates::builtin::get("builtin:asset-tag").unwrap();
        if nested {
            let frame = raw("inner").common().frame;
            let mut group = GroupElement {
                common: raw("outer").common().clone(),
                children: vec![raw("inner")],
            };
            group.common.frame = frame;
            doc.elements.push(Element::Group(group));
        } else {
            doc.elements.push(raw("raw-1"));
        }
        let mut req = request(JobOrigin::Api);
        req.untrusted_values = true;
        req.document = if mode == 2 {
            Document::Bytes {
                format: DocumentFormat::Label,
                data: serde_json::to_vec(&doc).unwrap().into(),
            }
        } else {
            Document::Label {
                doc: Box::new(doc),
                data: vec![record.clone()],
            }
        };
        req.options = PrintOptions::default();
        let err = printer.submit_with(req).await.err().unwrap();
        assert_eq!(err.code, ErrorCode::EUnsupportedOption, "mode={mode}");
        assert!(err.message.contains("raw"), "{err}");
    }
    assert!(
        vouched
            .manager
            .jobs(JobFilter::default())
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(spool_entries(vouched.dir.path()), 0);
    let conn = rusqlite::Connection::open(journal_path(&vouched)).unwrap();
    let counters: i64 = conn
        .query_row("SELECT COUNT(*) FROM label_counters", [], |r| r.get(0))
        .unwrap();
    assert_eq!(counters, 0);
}

/// CUR-01 / MD-16: a raw job is refused for untrusted values on a vouched driver,
/// from bytes or from a file, and writes nothing. The same job is accepted when
/// the values are trusted.
#[tokio::test(start_paused = true)]
async fn submit_untrusted_raw_job_refused() {
    use reyin_model::document::Language;
    let vouched = rig_with(Arc::new(VouchedZpl(ZplDriver))).await;
    let printer = vouched.manager.printer(&vouched.printer).await.unwrap();
    let raw = DocumentFormat::Raw(Language::Zpl);
    let file = vouched.dir.path().join("hostile.zpl");
    std::fs::write(&file, b"^XA^PQ9999^XZ").unwrap();
    let documents = [
        Document::Bytes {
            format: raw.clone(),
            data: Bytes::from_static(b"^XA^PQ9999^XZ"),
        },
        Document::File {
            format: Some(raw.clone()),
            path: file,
        },
        // Any language, including one this printer does not speak: refused as raw.
        Document::Bytes {
            format: DocumentFormat::Raw(Language::EscPos),
            data: Bytes::from_static(b"\x1b@\x1dV\x00"),
        },
        Document::Bytes {
            format: DocumentFormat::Raw(Language::Other("star-prnt".into())),
            data: Bytes::from_static(b"raw"),
        },
        // A declared raw format is refused before the file is opened.
        Document::File {
            format: Some(raw.clone()),
            path: vouched.dir.path().join("does-not-exist.zpl"),
        },
    ];
    for document in documents {
        let mut req = request(JobOrigin::Api);
        req.untrusted_values = true;
        req.document = document;
        let err = printer.submit_with(req).await.err().unwrap();
        assert_eq!(err.code, ErrorCode::EUnsupportedOption);
        assert!(err.message.contains("raw"), "{err}");
    }
    assert!(
        vouched
            .manager
            .jobs(JobFilter::default())
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(spool_entries(vouched.dir.path()), 0);
    let conn = rusqlite::Connection::open(journal_path(&vouched)).unwrap();
    let counters: i64 = conn
        .query_row("SELECT COUNT(*) FROM label_counters", [], |r| r.get(0))
        .unwrap();
    assert_eq!(counters, 0);
    // Trusted values: the same raw job is accepted.
    let mut ok = request(JobOrigin::Api);
    ok.document = Document::Bytes {
        format: raw,
        data: Bytes::from_static(b"^XA^FDx^FS^XZ"),
    };
    printer.submit_with(ok).await.unwrap();
}

/// S1: batch values are always external, so a batch-origin job without
/// `untrusted_values` is refused before any read or write, on a vouched driver too.
/// (Whether a non-vouched driver may be used with escape-only mode is a driver-gate
/// matter, not decided here.)
#[tokio::test(start_paused = true)]
async fn batch_origin_requires_untrusted_values() {
    let rig = rig().await;
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    let batch = || JobOrigin::Batch {
        batch: "01ARZ3NDEKTSV4RRFFQ69G5FAV".into(),
        chunk: 1,
    };
    let mut req = request(batch());
    req.untrusted_values = false;
    // A file that does not exist proves the refusal precedes any read.
    req.document = Document::File {
        format: None,
        path: rig.dir.path().join("never-read.png"),
    };
    let err = printer.submit_with(req).await.err().unwrap();
    assert_eq!(err.code, ErrorCode::EUnsupportedOption);
    assert!(err.message.contains("untrusted_values"), "{err}");
    assert!(
        rig.manager
            .jobs(JobFilter::default())
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(spool_entries(rig.dir.path()), 0);
    // Set explicitly, the same origin is accepted; other origins stay unaffected.
    let mut ok = request(batch());
    ok.untrusted_values = true;
    printer.submit_with(ok).await.unwrap();
    printer.submit_with(request(JobOrigin::Api)).await.unwrap();
}

/// A trusted label whose raw element holds a placeholder fails with a
/// message that names the element (never a value).
#[tokio::test(start_paused = true)]
async fn submit_trusted_label_raw_placeholder_names_the_element() {
    use reyin_model::label::{Element, ElementCommon, RawElement};
    let rig = rig().await;
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    let mut doc = reyin_templates::builtin::get("builtin:asset-tag").unwrap();
    doc.elements.push(Element::RawPassthrough(RawElement {
        common: ElementCommon {
            id: "raw-with-variable".to_string(),
            frame: reyin_model::geometry::Rect {
                x: reyin_model::units::Um(0),
                y: reyin_model::units::Um(0),
                w: reyin_model::units::Um(1000),
                h: reyin_model::units::Um(1000),
            },
            rotation: Default::default(),
            locked: false,
            hidden: false,
            print_if: None,
        },
        language: reyin_model::document::Language::Zpl,
        data: "^FD{{name}}^FS".to_string(),
    }));
    let mut req = request(JobOrigin::Api);
    req.document = Document::Label {
        doc: Box::new(doc),
        data: vec![reyin_templates::builtin::sample("builtin:asset-tag").unwrap()],
    };
    req.options = PrintOptions::default();
    let err = printer.submit_with(req).await.err().unwrap();
    assert_eq!(err.code, ErrorCode::EInvalidDocument);
    assert!(err.message.contains("raw-with-variable"), "{err}");
    assert_eq!(spool_entries(rig.dir.path()), 0);
}

#[tokio::test(start_paused = true)]
async fn submit_untrusted_default_false() {
    // A driver that is not automation_safe: if `Printer::submit` ever defaulted to
    // untrusted, this job would be refused.
    let rig = unsafe_rig().await;
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    // `Printer::submit` builds its own request: its default must be trusted,
    // or every existing caller would be refused on an unsafe driver.
    printer
        .submit(
            Document::Bytes {
                format: DocumentFormat::Png,
                data: png().into(),
            },
            label_options(),
        )
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn submit_automation_safe_in_capabilities() {
    let rig = unsafe_rig().await;
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    assert!(!printer.automation_safe().await.unwrap());

    let vouched = rig_with(Arc::new(VouchedZpl(ZplDriver))).await;
    let printer = vouched.manager.printer(&vouched.printer).await.unwrap();
    assert!(printer.automation_safe().await.unwrap());
    let mut req = request(JobOrigin::Api);
    req.untrusted_values = true;
    printer.submit_with(req).await.unwrap();
}

#[test]
fn drivers_automation_safe_default_false() {
    // A driver that has not passed the corpus keeps the trait default (false), and a
    // driver that did reports true through its own corpus test (DRV-6, DRV-7).
    let unpassed: Vec<Box<dyn Driver>> = vec![Box::new(reyin_model::testing::NullDriver)];
    for driver in unpassed {
        assert!(!driver.automation_safe(), "{}", driver.id());
    }
    let passed: Vec<Box<dyn Driver>> = vec![
        Box::new(ZplDriver),
        Box::new(reyin_driver_tspl::TsplDriver),
        Box::new(reyin_driver_niimbot::NiimbotDriver),
        Box::new(reyin_driver_brother_ql::BrotherQlDriver),
    ];
    for driver in passed {
        assert!(driver.automation_safe(), "{}", driver.id());
    }
}

// ---- queue order -----------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn core_queue_seq_orders_held_jobs() {
    let rig = rig().await;
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    let a = printer.submit_with(request(JobOrigin::Api)).await.unwrap();
    let b = printer.submit_with(request(JobOrigin::Api)).await.unwrap();
    let c = printer.submit_with(request(JobOrigin::Api)).await.unwrap();
    // A job submitted held gets the next sequence at submit.
    let order = |jobs: Vec<reyin_core::JobInfo>| jobs.into_iter().map(|j| j.id).collect::<Vec<_>>();
    assert_eq!(
        order(rig.manager.held_jobs().await.unwrap()),
        vec![a.id(), b.id(), c.id()]
    );
    // A batch takes part in the same sequence.
    let batch_id = new_id();
    let log = rig.manager.batch_log();
    let mut nb = batch(&batch_id, &rig.printer, None);
    nb.queue_seq = Some(10);
    log.create(nb, rows(1), Some(records()), template())
        .await
        .unwrap();
    let d = printer.submit_with(request(JobOrigin::Api)).await.unwrap();
    assert_eq!(
        order(rig.manager.held_jobs().await.unwrap()).last(),
        Some(&d.id()),
        "the next job goes after the batch at 10"
    );
    let conn = rusqlite::Connection::open(journal_path(&rig)).unwrap();
    let seq: i64 = conn
        .query_row(
            "SELECT queue_seq FROM jobs WHERE id = ?1",
            [d.id().0.to_string()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(seq, 11);
    // Reorder: put c first, a last.
    rig.manager
        .set_queue_seq(&QueueItem::Job(c.id()), 1)
        .await
        .unwrap();
    rig.manager
        .set_queue_seq(&QueueItem::Job(a.id()), 50)
        .await
        .unwrap();
    rig.manager
        .set_queue_seq(&QueueItem::Batch(batch_id.clone()), 2)
        .await
        .unwrap();
    assert_eq!(log.info(&batch_id).await.unwrap().queue_seq, Some(2));
    assert_eq!(
        order(rig.manager.held_jobs().await.unwrap()),
        vec![c.id(), b.id(), d.id(), a.id()]
    );
    // A job that is released leaves the held list; its sequence is kept.
    b.release().await.unwrap();
    assert!(!order(rig.manager.held_jobs().await.unwrap()).contains(&b.id()));
    assert_eq!(
        rig.manager
            .set_queue_seq(&QueueItem::Job(reyin_core::JobId::new()), 1)
            .await
            .unwrap_err()
            .code,
        ErrorCode::EJobNotFound
    );
}

// ---- downgrade refusal at the manager ------------------------------------------------

#[tokio::test(start_paused = true)]
async fn newer_journal_is_refused_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let manager = manager_in(dir.path(), Arc::new(VouchedZpl(ZplDriver))).await;
    manager.shutdown().await.unwrap();
    let path = dir.path().join("journal.sqlite");
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute(
        "INSERT INTO schema_migrations (version, applied_at) VALUES (99, 1)",
        [],
    )
    .unwrap();
    drop(conn);
    let before = std::fs::read(&path).unwrap();
    let provider = SimProvider::new();
    let err = Manager::builder()
        .data_dir(dir.path())
        .driver(Arc::new(ZplDriver))
        .transport(Arc::new(provider))
        .build()
        .await
        .err()
        .expect("a journal from a newer reyin must be refused");
    assert_eq!(err.code, ErrorCode::EJournal);
    assert!(err.message.contains("newer"), "{err}");
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "the refused journal is byte for byte unchanged"
    );
}

// ---- chunk numbers are issued once; job retention keeps unfinished batches -------------

#[tokio::test(start_paused = true)]
async fn batch_log_chunk_numbers_never_reissued() {
    let rig = rig().await;
    let log = rig.manager.batch_log();
    let id = new_id();
    create(&log, &id, &rig.printer, 3).await;
    assert_eq!(log.info(&id).await.unwrap().last_chunk, 0);

    // Chunk 1 is submitted, its job fails, and its rows move to chunk 2.
    log.queue_chunk(&id, 1, &[1, 2]).await.unwrap();
    let first = submit_chunk(&rig, &id, 1).await;
    log.attach_job(&id, 1, first.id()).await.unwrap();
    let failed = |row_no| RowUpdate {
        row_no,
        state: RowState::Failed,
        error_code: Some(ErrorCode::EMediaEmpty),
        skip_reason: None,
        attempts: Some(1),
    };
    log.mark_rows(&id, &[failed(1), failed(2)]).await.unwrap();
    log.queue_chunk(&id, 2, &[1, 2]).await.unwrap();
    assert_eq!(log.info(&id).await.unwrap().last_chunk, 2);
    assert!(
        log.rows(&id, RowFilter::default())
            .await
            .unwrap()
            .iter()
            .all(|r| r.chunk_no != Some(1)),
        "no row holds chunk 1 any more"
    );

    // Chunk 1 has no rows now, but its number is spent: reusing it would let a
    // second job carry (batch, 1) and make job_for_chunk ambiguous after a crash.
    for chunk in [1, 2] {
        assert_eq!(
            log.queue_chunk(&id, chunk, &[3]).await.unwrap_err().code,
            ErrorCode::EBatchState,
            "chunk {chunk}"
        );
    }
    assert_eq!(
        log.rows(
            &id,
            RowFilter {
                from_row: Some(3),
                limit: 1,
                ..Default::default()
            }
        )
        .await
        .unwrap()[0]
            .state,
        RowState::Pending,
        "the refused calls changed nothing"
    );
    assert_eq!(log.job_for_chunk(&id, 1).await.unwrap(), Some(first.id()));
    assert_eq!(log.info(&id).await.unwrap().last_chunk, 2);

    // The mark only moves up: a lower number is refused, a higher one is fine.
    log.queue_chunk(&id, 5, &[3]).await.unwrap();
    assert_eq!(log.info(&id).await.unwrap().last_chunk, 5);
    log.mark_rows(
        &id,
        &[RowUpdate {
            row_no: 3,
            state: RowState::Failed,
            error_code: Some(ErrorCode::EMediaEmpty),
            skip_reason: None,
            attempts: None,
        }],
    )
    .await
    .unwrap();
    assert_eq!(
        log.queue_chunk(&id, 4, &[3]).await.unwrap_err().code,
        ErrorCode::EBatchState
    );
}

/// A pack run sends the chunks of its printers independently, so it records them out of
/// number order; each number is still issued once (LP1 section 7.2).
#[tokio::test(start_paused = true)]
async fn pack_log_records_chunks_out_of_order_but_never_twice() {
    let rig = rig().await;
    let log = rig.manager.batch_log();
    let id = new_id();
    let mut new = batch(&id, &rig.printer, None);
    new.kind = BatchKind::Pack;
    log.create(new, rows(3), Some(records()), template())
        .await
        .unwrap();
    // Chunk 2 (another printer) is recorded before chunk 1.
    log.queue_chunk(&id, 2, &[2]).await.unwrap();
    log.queue_chunk(&id, 1, &[1]).await.unwrap();
    assert_eq!(
        log.info(&id).await.unwrap().last_chunk,
        2,
        "the mark only moves up"
    );
    // A number rows already carry is spent, in any order.
    for chunk in [1, 2] {
        assert_eq!(
            log.queue_chunk(&id, chunk, &[3]).await.unwrap_err().code,
            ErrorCode::EBatchState,
            "chunk {chunk}"
        );
    }
    // A job of the pack may run on another printer than the row names.
    let job = submit_chunk(&rig, &id, 1).await;
    log.attach_job(&id, 1, job.id()).await.unwrap();
    // A plain batch keeps the strict rule.
    let plain = new_id();
    create(&log, &plain, &rig.printer, 3).await;
    log.queue_chunk(&plain, 2, &[2]).await.unwrap();
    assert_eq!(
        log.queue_chunk(&plain, 1, &[1]).await.unwrap_err().code,
        ErrorCode::EBatchState
    );
}

#[tokio::test(start_paused = true)]
async fn batch_log_refuses_a_chunk_number_a_job_already_carries() {
    let rig = rig().await;
    let log = rig.manager.batch_log();
    let id = new_id();
    create(&log, &id, &rig.printer, 2).await;
    // A job for chunk 1 exists although no row was ever queued for it.
    let stray = submit_chunk(&rig, &id, 1).await;
    assert_eq!(
        log.queue_chunk(&id, 1, &[1]).await.unwrap_err().code,
        ErrorCode::EBatchState
    );
    // A second job for the same chunk is refused at submit (one job per chunk), so the
    // lookup stays unambiguous and always finds the first job.
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    let Err(err) = printer
        .submit_with(request(JobOrigin::Batch {
            batch: id.clone(),
            chunk: 1,
        }))
        .await
    else {
        panic!("a second job for chunk 1 is refused");
    };
    assert_eq!(err.code, ErrorCode::EBatchIdempotencyConflict);
    assert_eq!(log.job_for_chunk(&id, 1).await.unwrap(), Some(stray.id()));
    // Another chunk number is unaffected.
    submit_chunk(&rig, &id, 2).await;
}

#[tokio::test(start_paused = true)]
async fn retention_job_prune_keeps_jobs_of_unfinished_batches() {
    let dir = tempfile::tempdir().unwrap();
    let id = new_id();
    let (batch_job, plain_job);
    {
        let manager = manager_in(dir.path(), Arc::new(VouchedZpl(ZplDriver))).await;
        let found = manager.discover(Duration::from_millis(50)).await.unwrap();
        let log = manager.batch_log();
        create(&log, &id, &found[0].id, 2).await;
        log.queue_chunk(&id, 1, &[1, 2]).await.unwrap();
        let printer = manager.printer(&found[0].id).await.unwrap();
        batch_job = printer
            .submit_with(request(JobOrigin::Batch {
                batch: id.clone(),
                chunk: 1,
            }))
            .await
            .unwrap()
            .id();
        plain_job = printer
            .submit_with(request(JobOrigin::Api))
            .await
            .unwrap()
            .id();
        manager.shutdown().await.unwrap();
    }
    // Both jobs finished long ago; the crash came before mark_rows and the
    // machine stayed off for more than the retention period.
    let age = |sql: &str| {
        let conn = rusqlite::Connection::open(dir.path().join("journal.sqlite")).unwrap();
        conn.execute_batch(sql).unwrap();
    };
    age("UPDATE jobs SET state = 'completed', pause_reason = NULL,
            updated_at = updated_at - 8 * 86400");
    let manager = manager_in(dir.path(), Arc::new(VouchedZpl(ZplDriver))).await;
    let log = manager.batch_log();
    assert!(
        manager.job(&plain_job).await.is_err(),
        "an old finished job of no batch is pruned as before"
    );
    assert!(
        manager.job(&batch_job).await.is_ok(),
        "the job of an unfinished batch survives startup prune"
    );
    assert_eq!(log.job_for_chunk(&id, 1).await.unwrap(), Some(batch_job));
    manager.shutdown().await.unwrap();

    // Once the batch is terminal and old, the job goes with it.
    manager_in(dir.path(), Arc::new(VouchedZpl(ZplDriver)))
        .await
        .batch_log()
        .set_state(&id, BatchState::Completed, None, None)
        .await
        .unwrap();
    age("UPDATE batches SET updated_at = updated_at - 8 * 86400;
         UPDATE jobs SET updated_at = updated_at - 8 * 86400");
    let manager = manager_in(dir.path(), Arc::new(VouchedZpl(ZplDriver))).await;
    assert!(manager.job(&batch_job).await.is_err());
    assert_eq!(
        manager.batch_log().info(&id).await.unwrap_err().code,
        ErrorCode::EBatchNotFound
    );
    manager.shutdown().await.unwrap();
}

// ---- value source (CORE-9, DRV-11) -------------------------------------------------------

fn local_user() -> reyin_core::ValueSource {
    reyin_core::ValueSource::local_user(reyin_core::LocalUserStart::new(
        reyin_local_origin::LocalUserProof::cli_start(),
    ))
}

/// A batch chunk request on a driver that is not `automation_safe`.
async fn chunk_request(rig: &Rig) -> SubmitRequest {
    let id = new_id();
    create(&rig.manager.batch_log(), &id, &rig.printer, 1).await;
    request(JobOrigin::Batch {
        batch: id,
        chunk: 1,
    })
}

/// `submit::value_source_never_deserialized`: the default is `Unattended`, the type has no
/// serde implementation (compile_fail doctests in `value_source.rs`), and `SubmitRequest`
/// itself is not deserializable.
#[test]
fn submit_value_source_never_deserialized() {
    assert!(!reyin_core::ValueSource::default().is_local_user());
    assert_eq!(
        reyin_core::ValueSource::default(),
        reyin_core::ValueSource::unattended()
    );
    assert!(local_user().is_local_user());
    assert_eq!(local_user().entry_point().map(|e| e.as_str()), Some("cli"));
}

/// `submit::unattended_unsafe_driver_refused`
#[tokio::test(start_paused = true)]
async fn submit_unattended_unsafe_driver_refused() {
    let rig = unsafe_rig().await;
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    let req = chunk_request(&rig).await;
    assert!(!req.value_source.is_local_user());
    assert!(req.untrusted_values);
    let err = printer.submit_with(req).await.err().unwrap();
    assert_eq!(err.code, ErrorCode::EUnsupportedOption);
    assert!(err.message.contains("automation_safe"), "{err}");
}

/// `submit::local_user_unsafe_driver_escape_only`: a person-started batch prints on a
/// driver that has not passed the corpus; the same value source on a non-batch job, or
/// without `untrusted_values` staying set on a batch, gets no exception.
#[tokio::test(start_paused = true)]
async fn submit_local_user_unsafe_driver_escape_only() {
    let rig = unsafe_rig().await;
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    let mut req = chunk_request(&rig).await;
    req.value_source = local_user();
    printer.submit_with(req).await.unwrap();
    // The exception belongs to a batch: an API job with the same source is refused.
    let mut api = request(JobOrigin::Api);
    api.untrusted_values = true;
    api.value_source = local_user();
    let err = printer.submit_with(api).await.err().unwrap();
    assert_eq!(err.code, ErrorCode::EUnsupportedOption);
    // A batch job still may not lower the flag.
    let mut lowered = chunk_request(&rig).await;
    lowered.value_source = local_user();
    lowered.untrusted_values = false;
    assert!(printer.submit_with(lowered).await.is_err());
}

/// `core::local_user_still_refuses_raw_element` and `core::local_user_still_refuses_raw_job`
#[tokio::test(start_paused = true)]
async fn local_user_still_refuses_raw_element_and_raw_job() {
    use reyin_model::document::Language;
    let rig = unsafe_rig().await;
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    let mut job = chunk_request(&rig).await;
    job.value_source = local_user();
    job.document = Document::Bytes {
        format: DocumentFormat::Raw(Language::Zpl),
        data: Bytes::from_static(b"^XA^PQ9999^XZ"),
    };
    let err = printer.submit_with(job).await.err().unwrap();
    assert_eq!(err.code, ErrorCode::EUnsupportedOption);
    assert!(err.message.contains("raw"), "{err}");

    let mut doc = reyin_templates::builtin::get("builtin:asset-tag").unwrap();
    let elem = reyin_model::label::Element::RawPassthrough(reyin_model::label::RawElement {
        common: reyin_model::label::ElementCommon {
            id: "raw-1".to_string(),
            frame: reyin_model::geometry::Rect {
                x: reyin_model::units::Um(0),
                y: reyin_model::units::Um(0),
                w: reyin_model::units::Um(1000),
                h: reyin_model::units::Um(1000),
            },
            rotation: Default::default(),
            locked: false,
            hidden: false,
            print_if: None,
        },
        language: Language::Zpl,
        data: "^FO0,0^FDx^FS".to_string(),
    });
    doc.elements.insert(0, elem);
    let mut label = chunk_request(&rig).await;
    label.value_source = local_user();
    label.document = Document::Label {
        doc: Box::new(doc),
        data: vec![reyin_templates::builtin::sample("builtin:asset-tag").unwrap()],
    };
    label.options = PrintOptions::default();
    let err = printer.submit_with(label).await.err().unwrap();
    assert_eq!(err.code, ErrorCode::EUnsupportedOption);
    assert!(
        rig.manager
            .jobs(JobFilter::default())
            .await
            .unwrap()
            .is_empty()
    );
}

/// `drivers::escape_only_profile_not_automation_safe`: a person-started source never changes
/// what a driver reports; the exception is a property of the request, not of the driver.
#[tokio::test(start_paused = true)]
async fn drivers_escape_only_profile_not_automation_safe() {
    let rig = unsafe_rig().await;
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    let mut req = chunk_request(&rig).await;
    req.value_source = local_user();
    printer.submit_with(req).await.unwrap();
    assert!(!printer.automation_safe().await.unwrap());
}

/// `drivers::escape_only_profile_refused_for_unattended`: the same request without the
/// person-started source is refused on that driver.
#[tokio::test(start_paused = true)]
async fn drivers_escape_only_profile_refused_for_unattended() {
    let rig = unsafe_rig().await;
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    let req = chunk_request(&rig).await;
    assert_eq!(
        printer.submit_with(req).await.err().unwrap().code,
        ErrorCode::EUnsupportedOption
    );
}

/// A ZPL driver that forgets to expose its raw allow-list: raw must be refused, never
/// passed through unchecked (fail closed, spec DRV-10).
struct NoFilterZpl(ZplDriver);

impl Driver for NoFilterZpl {
    fn id(&self) -> &'static str {
        self.0.id()
    }
    fn language(&self) -> reyin_model::document::Language {
        self.0.language()
    }
    fn capabilities(
        &self,
        profile: &reyin_model::device::DeviceProfile,
    ) -> reyin_model::capabilities::Capabilities {
        self.0.capabilities(profile)
    }
    fn native_copies(&self, profile: &reyin_model::device::DeviceProfile) -> bool {
        self.0.native_copies(profile)
    }
    fn printable_width(
        &self,
        profile: &reyin_model::device::DeviceProfile,
        options: &reyin_model::options::ResolvedOptions,
    ) -> Result<reyin_model::units::Dots, reyin_model::Error> {
        self.0.printable_width(profile, options)
    }
    fn new_job(
        &self,
        profile: &reyin_model::device::DeviceProfile,
        setup: &reyin_model::raster::JobSetup,
    ) -> Result<Box<dyn reyin_model::driver::JobEncoder>, reyin_model::Error> {
        self.0.new_job(profile, setup)
    }
    fn settings_commands(
        &self,
        profile: &reyin_model::device::DeviceProfile,
        options: &reyin_model::options::ResolvedOptions,
        out: &mut Vec<u8>,
    ) -> Result<(), reyin_model::Error> {
        self.0.settings_commands(profile, options, out)
    }
    fn status_query(&self) -> Option<reyin_model::driver::StatusQuery> {
        self.0.status_query()
    }
    fn parse_status(
        &self,
        reply: &[u8],
    ) -> Result<reyin_model::driver::StatusParse, reyin_model::Error> {
        self.0.parse_status(reply)
    }
    fn probe(&self) -> Option<reyin_model::driver::ProbeQuery> {
        self.0.probe()
    }
    fn parse_probe(&self, reply: &[u8]) -> Option<reyin_model::driver::Identity> {
        self.0.parse_probe(reply)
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
    fn validate_options(&self, options: &serde_json::Value) -> Vec<String> {
        self.0.validate_options(options)
    }
    fn calibrate_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.calibrate_commands(out)
    }
    fn identify_commands(&self, out: &mut Vec<u8>) -> Option<()> {
        self.0.identify_commands(out)
    }
}

// ---- raw allow-list preflight (spec DRV-10) ----------------------------------

fn raw_element(id: &str, data: &str) -> reyin_model::label::Element {
    use reyin_model::label::{Element, ElementCommon, RawElement};
    Element::RawPassthrough(RawElement {
        common: ElementCommon {
            id: id.to_string(),
            frame: reyin_model::geometry::Rect {
                x: reyin_model::units::Um(0),
                y: reyin_model::units::Um(0),
                w: reyin_model::units::Um(1000),
                h: reyin_model::units::Um(1000),
            },
            rotation: Default::default(),
            locked: false,
            hidden: false,
            print_if: None,
        },
        language: reyin_model::document::Language::Zpl,
        data: data.to_string(),
    })
}

fn raw_job(data: &'static [u8]) -> SubmitRequest {
    let mut req = request(JobOrigin::Api);
    req.document = Document::Bytes {
        format: DocumentFormat::Raw(reyin_model::document::Language::Zpl),
        data: Bytes::from_static(data),
    };
    req
}

/// A counter-bearing label (the built-in asset tag) with `extra` raw elements in front.
fn label_with(extra: Vec<reyin_model::label::Element>) -> SubmitRequest {
    let mut doc = reyin_templates::builtin::get("builtin:asset-tag").unwrap();
    for (i, el) in extra.into_iter().enumerate() {
        doc.elements.insert(i, el);
    }
    let mut req = request(JobOrigin::Api);
    req.document = Document::Label {
        doc: Box::new(doc),
        data: vec![reyin_templates::builtin::sample("builtin:asset-tag").unwrap()],
    };
    req.options = PrintOptions::default();
    req
}

/// `core::raw_job_refused_before_journal`: a raw job the driver's allow-list refuses fails
/// at submit with `E_UNSUPPORTED_OPTION`, names the kind and offset but no payload byte,
/// and leaves no job row, spool file or counter.
#[tokio::test(start_paused = true)]
async fn raw_job_refused_before_journal() {
    let rig = rig().await;
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    for payload in [
        &b"^XA^FDsecret-sentinel^FS^PQ5^XZ"[..],
        b"~HS secret-sentinel",
        b"^XA^DFE:X.ZPL^FDsecret-sentinel^FS^XZ",
        b"^FO1,1^FDsecret-sentinel^FS",
        b"",
    ] {
        let mut req = raw_job(b"");
        req.document = Document::Bytes {
            format: DocumentFormat::Raw(reyin_model::document::Language::Zpl),
            data: Bytes::copy_from_slice(payload),
        };
        let err = printer.submit_with(req).await.err().unwrap();
        assert_eq!(err.code, ErrorCode::EUnsupportedOption, "{payload:?}");
        assert!(err.message.contains("raw payload refused"), "{err}");
        assert!(err.message.contains("at byte"), "{err}");
        assert!(!err.message.contains("secret-sentinel"), "{err}");
    }
    assert!(
        rig.manager
            .jobs(JobFilter::default())
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(spool_entries(rig.dir.path()), 0);
}

/// `core::raw_job_without_filter_driver_refused`: a driver that exposes no filter takes no
/// raw payload at all, even one that would be harmless.
#[tokio::test(start_paused = true)]
async fn raw_job_without_filter_driver_refused() {
    let rig = rig_with(Arc::new(NoFilterZpl(ZplDriver))).await;
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    let err = printer
        .submit_with(raw_job(b"^XA^FDx^FS^XZ"))
        .await
        .err()
        .unwrap();
    assert_eq!(err.code, ErrorCode::EUnsupportedOption);
    assert!(err.message.contains("not supported"), "{err}");
    let err = printer
        .submit_with(label_with(vec![raw_element("r1", "^FO0,0^FDx^FS")]))
        .await
        .err()
        .unwrap();
    assert_eq!(err.code, ErrorCode::EUnsupportedOption);
    assert!(err.message.contains("raw element 1"), "{err}");
    assert!(
        rig.manager
            .jobs(JobFilter::default())
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(spool_entries(rig.dir.path()), 0);
}

/// `core::raw_element_refusal_names_index_not_bytes`: the message holds the element number,
/// kind and offset, none of the payload; nothing reaches the spool, journal or counters.
#[tokio::test(start_paused = true)]
async fn raw_element_refusal_names_index_not_bytes() {
    let rig = rig().await;
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    // The second raw element is the bad one; a group nests it one level down.
    let group = reyin_model::label::Element::Group(reyin_model::label::GroupElement {
        common: match raw_element("g", "") {
            reyin_model::label::Element::RawPassthrough(r) => r.common,
            _ => unreachable!(),
        },
        children: vec![raw_element("r2", "^FO1,1^FDsecret-sentinel^FS^PQ9")],
    });
    let req = label_with(vec![raw_element("r1", "^FO0,0^FDok^FS"), group]);
    let err = printer.submit_with(req).await.err().unwrap();
    assert_eq!(err.code, ErrorCode::EUnsupportedOption);
    assert!(err.message.contains("raw element 2"), "{err}");
    assert!(err.message.contains("raw payload refused"), "{err}");
    assert!(
        err.message.contains("command not on the allow-list"),
        "{err}"
    );
    assert!(err.message.contains("at byte 27"), "{err}");
    assert!(!err.message.contains("secret-sentinel"), "{err}");
    assert!(!err.message.contains("PQ"), "{err}");
    assert!(
        rig.manager
            .jobs(JobFilter::default())
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(spool_entries(rig.dir.path()), 0);
    let conn = rusqlite::Connection::open(journal_path(&rig)).unwrap();
    let counters: i64 = conn
        .query_row("SELECT COUNT(*) FROM label_counters", [], |r| r.get(0))
        .unwrap();
    assert_eq!(counters, 0, "the counters were not advanced");
}

/// Raw elements are numbered in document order from 1 at submit time, hidden elements
/// included: a hidden element may print later (a `print_if` can show it), so it is checked
/// and counted. The encoder does not number them again.
#[tokio::test(start_paused = true)]
async fn raw_element_numbers_count_hidden_elements_from_one() {
    use reyin_model::label::Element;
    let rig = rig().await;
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    let hide = |element: Element| match element {
        Element::RawPassthrough(mut raw) => {
            raw.common.hidden = true;
            Element::RawPassthrough(raw)
        }
        other => other,
    };
    // A hidden bad element is element 1.
    let err = printer
        .submit_with(label_with(vec![
            hide(raw_element("r1", "^FO1,1^PQ9")),
            raw_element("r2", "^FO0,0^FDok^FS"),
        ]))
        .await
        .err()
        .unwrap();
    assert!(err.message.contains("raw element 1"), "{err}");
    // A hidden good element still advances the number: the bad one is element 2.
    let err = printer
        .submit_with(label_with(vec![
            hide(raw_element("r1", "^FO0,0^FDok^FS")),
            raw_element("r2", "^FO1,1^PQ9"),
        ]))
        .await
        .err()
        .unwrap();
    assert!(err.message.contains("raw element 2"), "{err}");
    // An element in another language is not judged here but still advances the number.
    let other = match raw_element("r1", "A0,0,0,1,1,1,N,\"x\"\n") {
        Element::RawPassthrough(mut raw) => {
            raw.language = reyin_model::document::Language::Epl;
            Element::RawPassthrough(raw)
        }
        other => other,
    };
    let err = printer
        .submit_with(label_with(vec![other, raw_element("r2", "^FO1,1^PQ9")]))
        .await
        .err()
        .unwrap();
    assert!(err.message.contains("raw element 2"), "{err}");
}

/// A trusted raw job and a trusted raw element that are on the allow-list are accepted.
#[tokio::test(start_paused = true)]
async fn trusted_raw_on_the_allow_list_is_accepted() {
    let rig = rig().await;
    let printer = rig.manager.printer(&rig.printer).await.unwrap();
    printer
        .submit_with(raw_job(b"^XA^FO10,10^FDhello^FS^XZ"))
        .await
        .unwrap();
    printer
        .submit_with(label_with(vec![raw_element("r1", "^FO0,0^FDx^FS")]))
        .await
        .unwrap();
}
