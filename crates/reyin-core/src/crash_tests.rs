//! Test-binary-only kill barriers; no failpoints are compiled into the library.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{
    Document, DocumentFormat, JobFilter, JobState, Manager, MediaSize, PauseReason, PrintOptions,
    ResumeFrom, Um,
};
use futures_util::StreamExt as _;
use reyin_model::device::TransportTuning;
use reyin_model::transport::{
    DeviceAddress, DeviceEvent, DiscoveredDevice, LinkState, Transport, TransportError,
    TransportInfo, TransportKind, TransportProvider,
};
use reyin_sim::{Emulator, SimDevice, SimProvider};
use std::{
    path::Path,
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, Instant},
};

pub(crate) fn checkpoint(name: &str) {
    if std::env::var("REYIN_TEST_CRASH_POINT").ok().as_deref() != Some(name) {
        return;
    }
    static SEEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let occurrence: usize = std::env::var("REYIN_TEST_CRASH_OCCURRENCE")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    if SEEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1 != occurrence {
        return;
    }
    let directory = std::env::var_os("REYIN_TEST_CRASH_DIR").expect("child test directory");
    std::fs::write(Path::new(&directory).join("barrier"), name).unwrap();
    // Parent kills this exact child PID after observing the barrier. This
    // process must never unwind or gracefully close SQLite before termination.
    loop {
        std::thread::park();
    }
}

async fn manager(path: &Path, device: &SimDevice) -> Manager {
    let provider = SimProvider::new();
    provider.add(device.clone());
    let profiles = path.join("test-profiles");
    std::fs::create_dir_all(&profiles).unwrap();
    std::fs::write(
        profiles.join("zebra.toml"),
        include_str!("../../reyin-profiles/profiles/devices/lab/zebra-zd421-203.toml").replace(
            r#"compression = "z64""#,
            r#"compression = "z64", use_native_copies = false"#,
        ),
    )
    .unwrap();
    let (catalog, issues) = reyin_profiles::Catalog::with_overrides(&profiles);
    assert!(issues.is_empty(), "{issues:?}");
    Manager::builder()
        .catalog(catalog)
        .data_dir(path)
        .driver(Arc::new(VouchedZpl(reyin_driver_zpl::ZplDriver)))
        .transport(Arc::new(CrashProvider(provider)))
        .poll_intervals(Duration::from_secs(3600), Duration::from_secs(3600))
        .build()
        .await
        .unwrap()
}

/// A ZPL driver that vouches for itself: batch jobs are untrusted by rule and core
/// refuses them on a driver that is not `automation_safe`.
struct VouchedZpl(reyin_driver_zpl::ZplDriver);

impl reyin_model::driver::Driver for VouchedZpl {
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

// Test transport splits a raster write at a reproducibly seeded byte offset.
// No production transport, device enumeration or network is involved.
struct CrashProvider(SimProvider);
#[async_trait::async_trait]
impl TransportProvider for CrashProvider {
    fn kind(&self) -> TransportKind {
        TransportKind::Sim
    }
    async fn discover(&self, timeout: Duration) -> Result<Vec<DiscoveredDevice>, TransportError> {
        self.0.discover(timeout).await
    }
    fn watch(&self) -> futures_core::stream::BoxStream<'static, DeviceEvent> {
        self.0.watch()
    }
    async fn open(
        &self,
        addr: &DeviceAddress,
        tuning: &TransportTuning,
    ) -> Result<Box<dyn Transport>, TransportError> {
        Ok(Box::new(CrashLink(self.0.open(addr, tuning).await?)))
    }
}
struct CrashLink(Box<dyn Transport>);
#[async_trait::async_trait]
impl Transport for CrashLink {
    fn info(&self) -> &TransportInfo {
        self.0.info()
    }
    async fn write_all(&self, bytes: &[u8]) -> Result<(), TransportError> {
        if bytes.len() > 64
            && std::env::var("REYIN_TEST_CRASH_POINT").ok().as_deref() == Some("wire-partial")
        {
            let seed: usize = std::env::var("REYIN_TEST_CRASH_OFFSET")
                .unwrap()
                .parse()
                .unwrap();
            let offset = 1 + seed % (bytes.len() - 1);
            self.0.write_all(&bytes[..offset]).await?;
            checkpoint("wire-partial");
            self.0.write_all(&bytes[offset..]).await
        } else {
            self.0.write_all(bytes).await
        }
    }
    async fn read(&self, bytes: &mut [u8], timeout: Duration) -> Result<usize, TransportError> {
        self.0.read(bytes, timeout).await
    }
    async fn soft_reset(&self) -> Result<(), TransportError> {
        self.0.soft_reset().await
    }
    fn link_state(&self) -> tokio::sync::watch::Receiver<LinkState> {
        self.0.link_state()
    }
    async fn close(&self) -> Result<(), TransportError> {
        self.0.close().await
    }
}

fn document() -> Document {
    let mut data = reyin_fixtures::input("black1_203dpi_2x1in.pwg");
    data.extend(reyin_fixtures::input("sgray8_300dpi_2x1in.pwg"));
    Document::Bytes {
        format: DocumentFormat::PwgRaster,
        data: data.into(),
    }
}

fn options() -> PrintOptions {
    PrintOptions {
        copies: Some(3),
        media_size: Some(MediaSize {
            width: Um::from_mm(20),
            length: Some(Um::from_mm(10)),
        }),
        ..Default::default()
    }
}

#[test]
#[ignore = "invoked only by seeded_crash_checkpoints_100"]
fn crash_child() {
    let Some(directory) = std::env::var_os("REYIN_TEST_CRASH_DIR") else {
        return;
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "crash");
        let manager = manager(Path::new(&directory), &device).await;
        let info = manager
            .add_manual(
                DeviceAddress {
                    kind: TransportKind::Sim,
                    address: device.address(),
                },
                "zebra-zd421-203",
            )
            .await
            .unwrap();
        let printer = manager.printer(&info.id).await.unwrap();
        let job = printer.submit(document(), options()).await.unwrap();
        job.wait().await.unwrap();
        panic!("requested crash barrier was never reached");
    });
}

struct KillOnDrop(Child);
impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Whether `info` is a valid state for a job found after a host restart: held
/// for the restart (it had not started), paused for the restart, or paused
/// with a non-empty doubt range that is exactly the unconfirmed labels.
fn valid_restart_state(info: &crate::JobInfo) -> bool {
    match (&info.state, &info.pause_reason) {
        (JobState::Held, Some(PauseReason::HostRestarted)) => true,
        (JobState::Paused, Some(PauseReason::HostRestarted)) => true,
        (
            JobState::Paused,
            Some(PauseReason::NeedsUser {
                doubtful_from,
                doubtful_to,
            }),
        ) => {
            doubtful_from <= doubtful_to
                && *doubtful_from == info.labels_confirmed + 1
                && *doubtful_to == info.labels_sent
        }
        _ => false,
    }
}

/// Poll until the restarted job is quiescent: held, or paused for the
/// restart with nothing doubtful, or asking about a non-empty doubt range.
async fn settle_after_restart(manager: &Manager, id: &reyin_model::ids::JobId) -> crate::JobInfo {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let info = manager.job(id).await.unwrap().info().await.unwrap();
        assert!(
            valid_restart_state(&info),
            "invalid restart state: {info:?}"
        );
        let doubtful = info.labels_sent > info.labels_confirmed;
        let settled = match info.state {
            JobState::Paused => {
                doubtful == matches!(info.pause_reason, Some(PauseReason::NeedsUser { .. }))
            }
            _ => true,
        };
        if settled {
            return info;
        }
        assert!(
            Instant::now() < deadline,
            "restarted job did not settle within 5 s: {info:?}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Run the crash child to `point`, SIGKILL it at the barrier and restart a
/// manager on the same data directory after waiting `delay`, so the printer
/// actor has already acted on the restarted job when it is first read.
async fn restart_after_crash(
    point: &str,
    occurrence: u64,
    delay: Duration,
) -> (tempfile::TempDir, SimDevice, Manager, crate::JobInfo) {
    let directory = tempfile::tempdir().unwrap();
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "crash_tests::crash_child",
            "--ignored",
            "--nocapture",
        ])
        .env("REYIN_TEST_CRASH_DIR", directory.path())
        .env("REYIN_TEST_CRASH_POINT", point)
        .env("REYIN_TEST_CRASH_OCCURRENCE", occurrence.to_string())
        .env("REYIN_TEST_CRASH_OFFSET", "0")
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut child = KillOnDrop(child);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !directory.path().join("barrier").exists() {
        assert!(child.0.try_wait().unwrap().is_none(), "child exited early");
        assert!(Instant::now() < deadline, "barrier timeout");
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    child.0.kill().unwrap();
    child.0.wait().unwrap();
    let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "crash");
    let manager = manager(directory.path(), &device).await;
    tokio::time::sleep(delay).await;
    let jobs = manager
        .jobs(JobFilter {
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(jobs.len(), 1);
    let info = settle_after_restart(&manager, &jobs[0].id).await;
    (directory, device, manager, info)
}

/// Nothing sent: after a restart the job waits for the person with the restart
/// reason, never a doubt range (here the actor acted well before the first read).
#[tokio::test]
async fn restart_with_nothing_doubtful_keeps_host_restarted() {
    let (_dir, device, manager, info) =
        restart_after_crash("wire-before", 1, Duration::from_millis(300)).await;
    assert_eq!((info.labels_sent, info.labels_confirmed), (0, 0));
    assert_eq!(info.state, JobState::Paused);
    assert_eq!(info.pause_reason, Some(PauseReason::HostRestarted));
    assert!(device.printed().is_empty(), "no auto-print on restart");
    manager.shutdown().await.unwrap();
}

/// Sent beyond confirmed: the doubt range is non-empty and exact.
#[tokio::test]
async fn restart_with_doubtful_labels_needs_user_with_valid_range() {
    let (_dir, device, manager, info) =
        restart_after_crash("progress-after", 1, Duration::from_millis(300)).await;
    assert!(info.labels_sent > info.labels_confirmed, "{info:?}");
    assert_eq!(info.state, JobState::Paused);
    assert_eq!(
        info.pause_reason,
        Some(PauseReason::NeedsUser {
            doubtful_from: info.labels_confirmed + 1,
            doubtful_to: info.labels_sent,
        })
    );
    assert!(device.printed().is_empty());
    manager.shutdown().await.unwrap();
}

#[tokio::test]
async fn seeded_crash_checkpoints_100() {
    const SEED: u64 = 0x21_c0ffee;
    let points = [
        "spool-before-publish",
        "spool-published",
        "journal-before-insert",
        "journal-inserted",
        "wire-before",
        "wire-after",
        "progress-before",
        "progress-after",
        "wire-partial",
    ];
    let mut seed = SEED;
    // Reference raster through the same public engine, with actual ink.
    let baseline_dir = tempfile::tempdir().unwrap();
    let baseline_device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "baseline");
    let baseline_manager = manager(baseline_dir.path(), &baseline_device).await;
    let info = baseline_manager
        .add_manual(
            DeviceAddress {
                kind: TransportKind::Sim,
                address: baseline_device.address(),
            },
            "zebra-zd421-203",
        )
        .await
        .unwrap();
    let printer = baseline_manager.printer(&info.id).await.unwrap();
    let job = printer.submit(document(), options()).await.unwrap();
    assert_eq!(job.wait().await.unwrap().state, JobState::Completed);
    let reference = baseline_device.printed();
    assert_eq!(reference.len(), 6);
    assert_ne!(
        reference[0].raster, reference[3].raster,
        "source pages must be distinguishable to detect a wrong resume index"
    );
    baseline_manager.shutdown().await.unwrap();

    for iteration in 0..100 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        // First cycle guarantees every boundary; later order is reproducibly seeded.
        let point = points[if iteration < points.len() {
            iteration
        } else {
            (seed >> 32) as usize % points.len()
        }];
        let occurrence = if point.starts_with("progress-") {
            1 + (seed >> 24) % 7
        } else {
            1
        };
        let directory = tempfile::tempdir().unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "crash_tests::crash_child",
                "--ignored",
                "--nocapture",
            ])
            .env("REYIN_TEST_CRASH_DIR", directory.path())
            .env("REYIN_TEST_CRASH_POINT", point)
            .env("REYIN_TEST_CRASH_OCCURRENCE", occurrence.to_string())
            .env("REYIN_TEST_CRASH_OFFSET", (seed >> 32).to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let mut child = KillOnDrop(child);
        let deadline = Instant::now() + Duration::from_secs(20);
        while !directory.path().join("barrier").exists() {
            assert!(
                child.0.try_wait().unwrap().is_none(),
                "seed {SEED:x} iteration {iteration} {point}: child exited before barrier"
            );
            assert!(
                Instant::now() < deadline,
                "seed {SEED:x} iteration {iteration} {point}: barrier timeout"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        child.0.kill().unwrap();
        let status = child.0.wait().unwrap();
        assert!(!status.success());
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt as _;
            assert_eq!(status.signal(), Some(9), "must exercise SIGKILL");
        }
        // Fresh printer models power loss, including loss of the receive buffer.
        let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "crash");
        let manager = manager(directory.path(), &device).await;
        let jobs = manager
            .jobs(JobFilter {
                limit: 10,
                ..Default::default()
            })
            .await
            .unwrap();
        if matches!(
            point,
            "spool-before-publish" | "spool-published" | "journal-before-insert"
        ) {
            assert!(
                jobs.is_empty(),
                "uncommitted submit must not become a queued job"
            );
        } else {
            assert_eq!(jobs.len(), 1, "durably committed job lost at {point}");
            // The printer actor acts on the restarted job on its own schedule
            // (heavy load lets it run first), so poll to a settled state and
            // accept only valid ones.
            let settled = settle_after_restart(&manager, &jobs[0].id).await;
            let info = &settled;
            // Assert the committed boundary independently of the recovered
            // counters, so resetting durable progress cannot make replay pass.
            let after_progress = |n: u64| -> (u32, u32) {
                if n == 0 {
                    (0, 0)
                } else if n == 7 {
                    (6, 6)
                } else {
                    (n as u32, 2 * ((n as u32 - 1) / 2))
                }
            };
            let expected_progress = match point {
                "progress-after" => after_progress(occurrence),
                "progress-before" => after_progress(occurrence - 1),
                _ => (0, 0),
            };
            assert_eq!(
                (info.labels_sent, info.labels_confirmed),
                expected_progress,
                "durable progress changed: iteration={iteration} point={point} occurrence={occurrence}"
            );
            assert!(matches!(info.state, JobState::Held | JobState::Paused));
            assert!(
                device.printed().is_empty(),
                "restart must require a decision"
            );
            let job = manager.job(&info.id).await.unwrap();
            if info.state == JobState::Paused {
                // This explicit decision authorizes replay of possibly printed
                // output. The test never treats absent physical evidence as a
                // confirmation that the old printer printed nothing.
                job.resume(ResumeFrom::FirstUnconfirmed).await.unwrap();
            } else {
                // A job that had not started is held after the restart: the
                // person's release is what prints it.
                job.release().await.unwrap();
            }
            let events = job.events();
            futures_util::pin_mut!(events);
            loop {
                let state = job.info().await.unwrap().state;
                if state.is_terminal() {
                    assert_eq!(state, JobState::Completed);
                    break;
                }
                assert!(events.next().await.is_some());
            }
            let pages = device.printed();
            assert_eq!(pages.len(), 6 - info.labels_confirmed as usize);
            assert!(
                pages
                    .iter()
                    .zip(&reference[info.labels_confirmed as usize..])
                    .all(|(p, expected)| p.raster == expected.raster
                        && p.width == expected.width
                        && p.length == expected.length),
                "remaining raster changed at {point}"
            );
        }
        manager.shutdown().await.unwrap();
    }
    eprintln!(
        "crash seed={SEED:x} iterations=100 boundaries=9: passed; explicit user replay at uncertain boundaries"
    );
}

// ---- batch log crash points -----------------------------------------
//
// The same kill-barrier pattern for the batch tables: a child process walks the
// life of two batches (create, queue a chunk, journal a job for it, attach the
// job, mark rows, delete, prune) and is SIGKILLed at one barrier per run. The
// parent reopens the data directory with a new `Manager` and asserts what the
// journal and the spool hold.

mod batch {
    use super::*;
    use crate::batch_log::{
        BatchKind, BatchLog, BatchState, NewBatch, NewRow, RecordsBlob, RowFilter, RowState,
        RowUpdate, TemplateBlob,
    };
    use crate::{ErrorCode, JobOrigin, SubmitRequest};
    use bytes::Bytes;
    use time::OffsetDateTime;

    fn id(n: u128) -> String {
        ulid::Ulid::from_parts(1_700_000_000_000, n).to_string()
    }

    fn new_batch(id: &str, printer: &reyin_model::ids::PrinterId) -> NewBatch {
        NewBatch {
            id: id.into(),
            title: "crash".into(),
            kind: BatchKind::Batch,
            template_id: None,
            printer: printer.clone(),
            state: BatchState::Running,
            pause_reason: None,
            chunk_size: 500,
            copies: 1,
            render_time: OffsetDateTime::from_unix_timestamp(1_700_000_000).unwrap(),
            options_json: "{}".into(),
            idempotency_key: None,
            label_total: 3,
            source_sha256: None,
            mapping_sha256: None,
            resumable: true,
            contains_secrets: false,
            queue_seq: None,
        }
    }

    fn rows() -> Vec<NewRow> {
        (1..=3)
            .map(|row_no| NewRow {
                row_no,
                state: RowState::Pending,
                error_code: None,
                skip_reason: None,
                source_line: None,
                issue_kind: None,
                member: None,
                group_no: None,
            })
            .collect()
    }

    fn records() -> RecordsBlob {
        RecordsBlob(Bytes::from_static(b"{\"a\":1}\n{\"a\":2}\n{\"a\":3}\n"))
    }

    fn template() -> TemplateBlob {
        TemplateBlob(Bytes::from_static(b"{\"t\":1}"))
    }

    async fn create(log: &BatchLog, id: &str, printer: &reyin_model::ids::PrinterId) {
        log.create(new_batch(id, printer), rows(), Some(records()), template())
            .await
            .unwrap();
    }

    #[test]
    #[ignore = "invoked only by batch_log_crash_points"]
    fn batch_crash_child() {
        let Some(directory) = std::env::var_os("REYIN_TEST_CRASH_DIR") else {
            return;
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "crash");
            let manager = manager(Path::new(&directory), &device).await;
            let info = manager
                .add_manual(
                    DeviceAddress {
                        kind: TransportKind::Sim,
                        address: device.address(),
                    },
                    "zebra-zd421-203",
                )
                .await
                .unwrap();
            let printer = manager.printer(&info.id).await.unwrap();
            let log = manager.batch_log();
            let first = id(1);
            create(&log, &first, &info.id).await;
            log.queue_chunk(&first, 1, &[1, 2]).await.unwrap();
            let job = printer
                .submit_with(SubmitRequest {
                    document: document(),
                    options: options(),
                    title: "chunk".into(),
                    origin: JobOrigin::Batch {
                        batch: first.clone(),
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
            log.attach_job(&first, 1, job.id()).await.unwrap();
            log.mark_rows(
                &first,
                &[RowUpdate {
                    row_no: 1,
                    state: RowState::Printed,
                    error_code: None,
                    skip_reason: None,
                    attempts: Some(1),
                }],
            )
            .await
            .unwrap();
            log.set_state(&first, BatchState::Completed, None, None)
                .await
                .unwrap();
            log.delete(&first).await.unwrap();
            let second = id(2);
            create(&log, &second, &info.id).await;
            log.set_state(&second, BatchState::Completed, None, None)
                .await
                .unwrap();
            log.prune(OffsetDateTime::now_utc() + time::Duration::days(1))
                .await
                .unwrap();
            panic!("requested crash barrier was never reached");
        });
    }

    #[tokio::test]
    async fn batch_log_crash_points() {
        // `(point, occurrence)`: the write sequence of a create is the directory, then per
        // file a synced temporary file and the rename; "batch-file-synced" fires once per file.
        let points = [
            "batch-dir-created",
            "batch-file-synced",
            "batch-file-synced#2",
            "batch-template-written",
            "batch-files-written",
            "batch-create-before-commit",
            "batch-created",
            "batch-chunk-queued",
            "journal-inserted",
            "batch-job-attached",
            "batch-mark-before-commit",
            "batch-rows-marked",
            "batch-deleted-rows",
            "batch-pruned-rows",
        ];
        for point in points {
            let (point, occurrence) = match point.split_once('#') {
                Some((p, n)) => (p, n),
                None => (point, "1"),
            };
            let directory = tempfile::tempdir().unwrap();
            let child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "crash_tests::batch::batch_crash_child",
                    "--ignored",
                    "--nocapture",
                ])
                .env("REYIN_TEST_CRASH_DIR", directory.path())
                .env("REYIN_TEST_CRASH_POINT", point)
                .env("REYIN_TEST_CRASH_OCCURRENCE", occurrence)
                .stdout(Stdio::null())
                .stderr(Stdio::inherit())
                .spawn()
                .unwrap();
            let mut child = KillOnDrop(child);
            let deadline = Instant::now() + Duration::from_secs(30);
            while !directory.path().join("barrier").exists() {
                assert!(
                    child.0.try_wait().unwrap().is_none(),
                    "{point}: child exited before barrier"
                );
                assert!(Instant::now() < deadline, "{point}: barrier timeout");
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            child.0.kill().unwrap();
            assert!(!child.0.wait().unwrap().success());

            let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "crash");
            let manager = manager(directory.path(), &device).await;
            let log = manager.batch_log();
            let (first, second) = (id(1), id(2));
            let dir = |id: &str| directory.path().join("spool").join(format!("batch-{id}"));
            let jobs = manager.jobs(JobFilter::default()).await.unwrap();
            let row_states = |rows: &[crate::batch_log::BatchRowRecord]| {
                rows.iter().map(|r| r.state).collect::<Vec<_>>()
            };
            match point {
                // Files durable, row never committed: the startup sweep removes them.
                "batch-dir-created"
                | "batch-file-synced"
                | "batch-template-written"
                | "batch-files-written"
                | "batch-create-before-commit" => {
                    assert_eq!(
                        log.info(&first).await.unwrap_err().code,
                        ErrorCode::EBatchNotFound
                    );
                    assert!(!dir(&first).exists(), "orphan directory swept at startup");
                    assert!(log.load_unfinished().await.unwrap().is_empty());
                }
                // Committed: both files verify and every row is pending.
                "batch-created" => {
                    assert_eq!(log.read_template(&first).await.unwrap(), template().0);
                    assert_eq!(log.read_records(&first).await.unwrap(), records().0);
                    let info = log.info(&first).await.unwrap();
                    assert_eq!((info.counts.pending, info.row_total), (3, 3));
                    assert_eq!(log.load_unfinished().await.unwrap().len(), 1);
                    assert!(jobs.is_empty());
                }
                // Chunk recorded, nothing submitted: the layer above resubmits it once.
                "batch-chunk-queued" => {
                    let rows = log.rows(&first, RowFilter::default()).await.unwrap();
                    assert_eq!(
                        row_states(&rows),
                        vec![RowState::Queued, RowState::Queued, RowState::Pending]
                    );
                    assert!(rows.iter().all(|r| r.job.is_none()));
                    assert!(log.job_for_chunk(&first, 1).await.unwrap().is_none());
                    assert!(jobs.is_empty());
                }
                // Job journaled, row not yet attached: lookup by origin finds the
                // job, so the chunk is never submitted twice.
                "journal-inserted" => {
                    assert_eq!(jobs.len(), 1);
                    assert_eq!(
                        jobs[0].origin,
                        JobOrigin::Batch {
                            batch: first.clone(),
                            chunk: 1
                        }
                    );
                    assert_eq!(
                        log.job_for_chunk(&first, 1).await.unwrap(),
                        Some(jobs[0].id)
                    );
                    let rows = log.rows(&first, RowFilter::default()).await.unwrap();
                    assert!(rows.iter().all(|r| r.job.is_none()));
                    // The layer above re-attaches; a second job is impossible.
                    log.attach_job(&first, 1, jobs[0].id).await.unwrap();
                }
                "batch-job-attached" => {
                    assert_eq!(jobs.len(), 1);
                    let rows = log.rows(&first, RowFilter::default()).await.unwrap();
                    assert_eq!(rows[0].job, Some(jobs[0].id));
                    assert_eq!(rows[1].job, Some(jobs[0].id));
                    assert!(rows[2].job.is_none());
                }
                // The transaction never committed: not one row changed.
                "batch-mark-before-commit" => {
                    let rows = log.rows(&first, RowFilter::default()).await.unwrap();
                    assert_eq!(
                        row_states(&rows),
                        vec![RowState::Queued, RowState::Queued, RowState::Pending]
                    );
                    assert_eq!(rows[0].attempts, 0);
                }
                "batch-rows-marked" => {
                    let rows = log.rows(&first, RowFilter::default()).await.unwrap();
                    assert_eq!(
                        row_states(&rows),
                        vec![RowState::Printed, RowState::Queued, RowState::Pending]
                    );
                    assert_eq!(rows[0].attempts, 1);
                }
                // Rows deleted, directory still there: startup removes it.
                "batch-deleted-rows" => {
                    assert_eq!(
                        log.info(&first).await.unwrap_err().code,
                        ErrorCode::EBatchNotFound
                    );
                    assert!(!dir(&first).exists());
                }
                "batch-pruned-rows" => {
                    assert_eq!(
                        log.info(&second).await.unwrap_err().code,
                        ErrorCode::EBatchNotFound
                    );
                    assert!(!dir(&second).exists());
                    assert!(!dir(&first).exists());
                }
                other => unreachable!("{other}"),
            }
            manager.shutdown().await.unwrap();
        }
        eprintln!("batch crash points=13: passed");
    }
}
