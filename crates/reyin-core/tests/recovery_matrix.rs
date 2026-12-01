//! Recovery checks against real drivers and the simulator's physical output.
#![allow(clippy::unwrap_used)]

use std::{sync::Arc, time::Duration};

use futures_util::StreamExt as _;

use reyin_core::{
    Document, DocumentFormat, Job, JobState, Manager, MediaSize, PrintOptions, ResumeFrom, Um,
};
use reyin_model::{
    driver::Driver,
    transport::{DeviceAddress, TransportKind},
};
use reyin_profiles::Catalog;
use reyin_sim::{Emulator, Fault, SimDevice, SimProvider};

#[derive(Clone, Copy, Debug)]
enum Protocol {
    ZplNative,
    ZplSoftware,
    BrotherQl,
    Tspl,
}

struct Rig {
    manager: Manager,
    device: SimDevice,
    printer: reyin_core::Printer,
    width_mm: i32,
    supports_cancel: bool,
    _dir: tempfile::TempDir,
}

impl Rig {
    async fn new(protocol: Protocol, faults: Vec<Fault>) -> Self {
        Self::with_auto(protocol, faults, false).await
    }

    async fn with_auto(protocol: Protocol, faults: Vec<Fault>, automatic: bool) -> Self {
        let (emulator, profile, driver): (_, _, Arc<dyn Driver>) = match protocol {
            Protocol::ZplNative | Protocol::ZplSoftware => (
                Emulator::Zpl,
                "zebra-zd421-203",
                Arc::new(reyin_driver_zpl::ZplDriver),
            ),
            Protocol::BrotherQl => (
                Emulator::BrotherQl,
                "brother-ql-820nwb",
                Arc::new(reyin_driver_brother_ql::BrotherQlDriver),
            ),
            Protocol::Tspl => (
                Emulator::Tspl,
                "generic-tspl-203",
                Arc::new(reyin_driver_tspl::TsplDriver),
            ),
        };
        let supports_cancel = driver.cancel_commands(&mut Vec::new()).is_some();
        assert_eq!(
            supports_cancel,
            matches!(protocol, Protocol::ZplNative | Protocol::ZplSoftware)
        );
        let dir = tempfile::tempdir().unwrap();
        let mut catalog = Catalog::builtin().clone();
        if matches!(protocol, Protocol::ZplSoftware) {
            let overrides = dir.path().join("profiles");
            std::fs::create_dir(&overrides).unwrap();
            let source = include_str!(
                "../../../crates/reyin-profiles/profiles/devices/lab/zebra-zd421-203.toml"
            )
            .replace(
                "compression = \"z64\"",
                "compression = \"z64\", use_native_copies = false",
            );
            std::fs::write(overrides.join("zebra.toml"), source).unwrap();
            let (loaded, issues) = Catalog::with_overrides(&overrides);
            assert!(issues.is_empty(), "{issues:?}");
            assert_eq!(
                loaded
                    .device(profile)
                    .unwrap()
                    .driver_options
                    .get("use_native_copies")
                    .and_then(serde_json::Value::as_bool),
                Some(false)
            );
            catalog = loaded;
        }
        let device = SimDevice::new(emulator, profile, "matrix").with_faults(faults);
        let provider = SimProvider::new();
        provider.add(device.clone());
        let manager = Manager::builder()
            .data_dir(dir.path())
            .catalog(catalog)
            .resume_policy(reyin_core::ResumePolicyDefaults {
                printer_fault: if automatic {
                    reyin_core::ResumePolicy::Auto
                } else {
                    reyin_core::ResumePolicy::Ask
                },
                host_restart: reyin_core::ResumePolicy::Ask,
            })
            .driver(driver)
            .transport(Arc::new(provider))
            .poll_intervals(Duration::from_secs(3600), Duration::from_secs(3600))
            .build()
            .await
            .unwrap();
        let info = if matches!(protocol, Protocol::ZplNative | Protocol::ZplSoftware) {
            manager
                .discover(Duration::from_millis(50))
                .await
                .unwrap()
                .remove(0)
        } else {
            manager
                .add_manual(
                    DeviceAddress {
                        kind: TransportKind::Sim,
                        address: device.address(),
                    },
                    profile,
                )
                .await
                .unwrap()
        };
        let printer = manager.printer(&info.id).await.unwrap();
        Self {
            manager,
            device,
            printer,
            supports_cancel,
            width_mm: if matches!(protocol, Protocol::BrotherQl) {
                62
            } else {
                20
            },
            _dir: dir,
        }
    }

    async fn submit(&self) -> Job {
        self.submit_copies(3).await
    }

    async fn submit_copies(&self, copies: u32) -> Job {
        self.submit_safe(copies, false).await
    }

    async fn submit_safe(&self, copies: u32, reprint_safe: bool) -> Job {
        self.printer
            .submit_with(reyin_core::SubmitRequest {
                document: Document::Bytes {
                    format: DocumentFormat::Png,
                    data: reyin_fixtures::input("gradient_400x300.png").into(),
                },
                options: PrintOptions {
                    copies: Some(copies),
                    media_size: Some(MediaSize {
                        width: Um::from_mm(self.width_mm),
                        length: Some(Um::from_mm(10)),
                    }),
                    ..Default::default()
                },
                title: String::new(),
                origin: reyin_core::JobOrigin::Api,
                hold: false,
                reprint_safe,
                contains_secrets: false,
                render_time: None,
                untrusted_values: false,
                value_source: Default::default(),
            })
            .await
            .unwrap()
    }
}

async fn until(job: &Job, state: JobState) {
    let events = job.events();
    futures_util::pin_mut!(events);
    loop {
        let info = job.info().await.unwrap();
        if info.state == state {
            return;
        }
        assert!(
            !info.state.is_terminal(),
            "expected {state:?}, got {info:?}"
        );
        assert!(
            events.next().await.is_some(),
            "event stream ended before {state:?}"
        );
    }
}

fn assert_rasters(device: &SimDevice, count: usize) {
    let pages = device.printed();
    assert_eq!(pages.len(), count);
    assert!(pages.iter().all(|page| page.raster == pages[0].raster));
    assert!(
        pages[0].raster.iter().any(|byte| *byte != 0),
        "oracle must include actual ink"
    );
}

async fn no_fault_control(protocol: Protocol) {
    let rig = Rig::new(protocol, vec![]).await;
    let job = rig.submit().await;
    until(&job, JobState::Completed).await;
    assert_eq!(job.info().await.unwrap().labels_confirmed, 3);
    assert_rasters(&rig.device, 3);
    if matches!(protocol, Protocol::BrotherQl) {
        // The protocol emits the full 720-dot head, padding the 696-dot
        // printable raster with 12 blank dots on either side.
        let pages = rig.device.printed();
        assert_eq!(pages[0].width, 720);
        for row in pages[0].raster.as_chunks::<90>().0 {
            assert_eq!(
                (row[0], row[1] & 0xf0, row[88] & 0x0f, row[89]),
                (0, 0, 0, 0)
            );
        }
    }
    rig.manager.shutdown().await.unwrap();
}

async fn paused_cancel(protocol: Protocol) {
    let rig = Rig::new(protocol, vec![Fault::PaperOutAfterLabels(1)]).await;
    let job = rig.submit().await;
    until(&job, JobState::Paused).await;
    assert_rasters(&rig.device, 1);
    let sent_before_cancel = job.info().await.unwrap().labels_sent as usize;
    job.cancel().await.unwrap();
    until(&job, JobState::Canceled).await;
    rig.device.reload_media();
    rig.device.advance_time(Duration::from_secs(60));
    // Drivers without a cancel command cannot erase buffered physical output.
    // TSPL documents its lack of a universal command; Brother currently also
    // inherits the unsupported default. Keep that limit explicit.
    assert_rasters(
        &rig.device,
        if rig.supports_cancel {
            1
        } else {
            sent_before_cancel
        },
    );
    rig.manager.shutdown().await.unwrap();
}

async fn retained_buffer_resume(protocol: Protocol) {
    let rig = Rig::new(protocol, vec![Fault::PaperOutAfterLabels(1)]).await;
    let job = rig.submit().await;
    until(&job, JobState::Paused).await;
    assert_rasters(&rig.device, 1);
    rig.device.reload_media();
    job.resume(ResumeFrom::FirstUnconfirmed).await.unwrap();
    until(&job, JobState::Completed).await;
    assert_eq!(job.info().await.unwrap().labels_confirmed, 3);
    assert_rasters(&rig.device, 3);
    rig.manager.shutdown().await.unwrap();
}

macro_rules! recovery_case {
    ($name:ident, $protocol:ident, $run:ident) => {
        #[tokio::test(start_paused = true)]
        async fn $name() {
            $run(Protocol::$protocol).await;
        }
    };
}
recovery_case!(zpl_native_no_fault, ZplNative, no_fault_control);
recovery_case!(zpl_native_paused_cancel, ZplNative, paused_cancel);
recovery_case!(
    zpl_native_retained_resume,
    ZplNative,
    retained_buffer_resume
);
recovery_case!(zpl_software_no_fault, ZplSoftware, no_fault_control);
recovery_case!(zpl_software_paused_cancel, ZplSoftware, paused_cancel);
recovery_case!(
    zpl_software_retained_resume,
    ZplSoftware,
    retained_buffer_resume
);
recovery_case!(brother_ql_no_fault, BrotherQl, no_fault_control);
recovery_case!(brother_ql_paused_cancel, BrotherQl, paused_cancel);
recovery_case!(
    brother_ql_retained_resume,
    BrotherQl,
    retained_buffer_resume
);
recovery_case!(tspl_no_fault, Tspl, no_fault_control);
recovery_case!(tspl_paused_cancel, Tspl, paused_cancel);
recovery_case!(tspl_retained_resume, Tspl, retained_buffer_resume);

/// Physical-output oracle across 10,000 labels. Both native and software copy
/// paths encounter reproducibly selected media/ribbon faults inside each batch.
#[tokio::test(start_paused = true)]
async fn seeded_fault_soak_10000_labels() {
    const SEED: u64 = 0x21_500a;
    let mut seed = SEED;
    let mut pauses = 0;
    for protocol in [Protocol::ZplNative, Protocol::ZplSoftware] {
        let rig = Rig::new(protocol, vec![]).await;
        for batch in 0..500 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            let before = batch * 10;
            let trigger = before + 1 + ((seed >> 32) % 9) as u32;
            let ribbon = seed & 1 != 0;
            rig.device.clone().with_faults(vec![if ribbon {
                Fault::RibbonOutAfterLabels(trigger)
            } else {
                Fault::PaperOutAfterLabels(trigger)
            }]);
            let job = rig.submit_copies(10).await;
            until(&job, JobState::Paused).await;
            pauses += 1;
            assert_eq!(
                rig.device.printed().len(),
                trigger as usize,
                "seed={SEED:x} protocol={protocol:?} batch={batch}"
            );
            let parked = job.info().await.unwrap();
            assert!(parked.labels_confirmed <= parked.labels_sent);
            if ribbon {
                rig.device.reload_ribbon();
            } else {
                rig.device.reload_media();
            }
            job.resume(ResumeFrom::FirstUnconfirmed).await.unwrap();
            until(&job, JobState::Completed).await;
            let done = job.info().await.unwrap();
            assert_eq!((done.labels_sent, done.labels_confirmed), (10, 10));
            assert_eq!(
                rig.device.printed().len(),
                (before + 10) as usize,
                "lost or duplicate label: seed={SEED:x} protocol={protocol:?} batch={batch}"
            );
        }
        assert_rasters(&rig.device, 5000);
        rig.manager.shutdown().await.unwrap();
    }
    eprintln!(
        "soak seed={SEED:x} labels=10000 pauses={pauses} native/software=5000/5000 lost=0 duplicates=0"
    );
}

/// A link can disappear after the whole native batch printed but before the
/// first counter reply. Reconnection at a new address must not replay it silently.
async fn reconnect_with_doubt(reprint_safe: bool, decision: ResumeFrom) {
    use reyin_sim::SimEvent;
    let control = Rig::new(Protocol::ZplNative, vec![]).await;
    let job = control.submit().await;
    until(&job, JobState::Completed).await;
    let mut received = 0u64;
    let mut after_page = None;
    for event in control.device.timeline() {
        if let SimEvent::Received(n) = event {
            received += n as u64;
            if n > 64 {
                after_page = Some(received + 1);
                break;
            }
        }
    }
    control.manager.shutdown().await.unwrap();
    // Keep virtual time frozen while discovery's journal thread handles the
    // hotplug. Automatic clock advancement would skip straight to timeout.
    let clock_guard = tokio::spawn(async {
        loop {
            tokio::task::yield_now().await;
        }
    });
    let rig = Rig::new(
        Protocol::ZplNative,
        vec![Fault::UnplugAt {
            after_bytes: after_page.expect("control must write a raster"),
            replug_after: None,
            new_port: true,
        }],
    )
    .await;
    let job = rig.submit_safe(3, reprint_safe).await;
    let events = job.events();
    futures_util::pin_mut!(events);
    loop {
        if matches!(
            events.next().await.unwrap(),
            reyin_core::Event::JobReconnecting { .. }
        ) {
            break;
        }
    }
    // Replug synchronously on the event: awaiting a journal query here can
    // allow virtual time to advance to the 30-second reconnect deadline.
    assert_rasters(&rig.device, 3);
    let old_address = rig.device.address();
    rig.device.replug(true);
    assert_ne!(rig.device.address(), old_address);
    if reprint_safe {
        until(&job, JobState::Completed).await;
        assert_rasters(&rig.device, 6);
        clock_guard.abort();
        rig.manager.shutdown().await.unwrap();
        return;
    }
    until(&job, JobState::Paused).await;
    assert_eq!(
        job.info().await.unwrap().pause_reason,
        Some(reyin_core::PauseReason::NeedsUser {
            doubtful_from: 1,
            doubtful_to: 3
        })
    );
    assert_rasters(&rig.device, 3);
    clock_guard.abort();
    job.resume(decision).await.unwrap();
    until(&job, JobState::Completed).await;
    assert_rasters(
        &rig.device,
        if decision == ResumeFrom::Skip { 3 } else { 6 },
    );
    rig.manager.shutdown().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn reconnect_with_doubt_skip_avoids_duplicate() {
    reconnect_with_doubt(false, ResumeFrom::Skip).await;
}
#[tokio::test(start_paused = true)]
async fn reconnect_with_doubt_explicit_replay_is_allowed() {
    reconnect_with_doubt(false, ResumeFrom::FirstUnconfirmed).await;
}
#[tokio::test(start_paused = true)]
async fn reconnect_reprint_safe_automatically_replays() {
    reconnect_with_doubt(true, ResumeFrom::FirstUnconfirmed).await;
}

async fn automatic_retained_resume(protocol: Protocol) {
    let rig = Rig::with_auto(protocol, vec![Fault::PaperOutAfterLabels(1)], true).await;
    let job = rig.submit().await;
    until(&job, JobState::Paused).await;
    rig.device.reload_media();
    until(&job, JobState::Completed).await;
    assert_eq!(job.info().await.unwrap().labels_confirmed, 3);
    assert_rasters(&rig.device, 3);
    rig.manager.shutdown().await.unwrap();
}

async fn automatic_lost_buffer_requires_decision(protocol: Protocol) {
    let rig = Rig::with_auto(protocol, vec![Fault::PaperOutAfterLabels(1)], true).await;
    let job = rig.submit().await;
    until(&job, JobState::Paused).await;
    let parked = job.info().await.unwrap();
    assert!(parked.labels_sent > parked.labels_confirmed);
    rig.device.power_off();
    rig.device.reload_media();
    rig.device.replug(false);
    let events = job.events();
    futures_util::pin_mut!(events);
    loop {
        let info = job.info().await.unwrap();
        if matches!(
            info.pause_reason,
            Some(reyin_core::PauseReason::NeedsUser { .. })
        ) {
            break;
        }
        assert!(
            !info.state.is_terminal(),
            "uncertain job auto-replayed: {info:?}"
        );
        assert!(events.next().await.is_some());
    }
    assert_rasters(&rig.device, 1);
    rig.manager.shutdown().await.unwrap();
}
recovery_case!(
    zpl_native_auto_retained,
    ZplNative,
    automatic_retained_resume
);
recovery_case!(
    zpl_software_auto_retained,
    ZplSoftware,
    automatic_retained_resume
);
recovery_case!(
    brother_ql_auto_retained,
    BrotherQl,
    automatic_retained_resume
);
recovery_case!(tspl_auto_retained, Tspl, automatic_retained_resume);
recovery_case!(
    zpl_native_auto_lost_buffer,
    ZplNative,
    automatic_lost_buffer_requires_decision
);
recovery_case!(
    zpl_software_auto_lost_buffer,
    ZplSoftware,
    automatic_lost_buffer_requires_decision
);
recovery_case!(
    brother_ql_auto_lost_buffer,
    BrotherQl,
    automatic_lost_buffer_requires_decision
);
recovery_case!(
    tspl_auto_lost_buffer,
    Tspl,
    automatic_lost_buffer_requires_decision
);

struct FeedFailureProvider {
    inner: SimProvider,
    feeds: Arc<std::sync::atomic::AtomicUsize>,
}
struct FeedFailureLink {
    inner: Box<dyn reyin_model::transport::Transport>,
    feeds: Arc<std::sync::atomic::AtomicUsize>,
}
#[async_trait::async_trait]
impl reyin_model::transport::TransportProvider for FeedFailureProvider {
    fn kind(&self) -> TransportKind {
        TransportKind::Sim
    }
    async fn discover(
        &self,
        timeout: Duration,
    ) -> Result<Vec<reyin_model::transport::DiscoveredDevice>, reyin_model::transport::TransportError>
    {
        self.inner.discover(timeout).await
    }
    fn watch(
        &self,
    ) -> futures_core::stream::BoxStream<'static, reyin_model::transport::DeviceEvent> {
        self.inner.watch()
    }
    async fn open(
        &self,
        address: &DeviceAddress,
        tuning: &reyin_model::device::TransportTuning,
    ) -> Result<Box<dyn reyin_model::transport::Transport>, reyin_model::transport::TransportError>
    {
        Ok(Box::new(FeedFailureLink {
            inner: self.inner.open(address, tuning).await?,
            feeds: self.feeds.clone(),
        }))
    }
}
#[async_trait::async_trait]
impl reyin_model::transport::Transport for FeedFailureLink {
    fn info(&self) -> &reyin_model::transport::TransportInfo {
        self.inner.info()
    }
    async fn write_all(&self, bytes: &[u8]) -> Result<(), reyin_model::transport::TransportError> {
        self.inner.write_all(bytes).await?;
        if bytes == b"~PH" {
            self.feeds.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Err(reyin_model::transport::TransportError::Timeout);
        }
        Ok(())
    }
    async fn read(
        &self,
        bytes: &mut [u8],
        timeout: Duration,
    ) -> Result<usize, reyin_model::transport::TransportError> {
        self.inner.read(bytes, timeout).await
    }
    async fn soft_reset(&self) -> Result<(), reyin_model::transport::TransportError> {
        self.inner.soft_reset().await
    }
    fn link_state(&self) -> tokio::sync::watch::Receiver<reyin_model::transport::LinkState> {
        self.inner.link_state()
    }
    async fn close(&self) -> Result<(), reyin_model::transport::TransportError> {
        self.inner.close().await
    }
}

#[tokio::test(start_paused = true)]
async fn uncertain_blank_feed_is_never_automatically_retried() {
    let directory = tempfile::tempdir().unwrap();
    let profiles = directory.path().join("profiles");
    std::fs::create_dir(&profiles).unwrap();
    std::fs::write(
        profiles.join("zebra.toml"),
        include_str!("../../../crates/reyin-profiles/profiles/devices/lab/zebra-zd421-203.toml")
            .replace("feed_after_reload = false", "feed_after_reload = true"),
    )
    .unwrap();
    let (catalog, issues) = Catalog::with_overrides(&profiles);
    assert!(issues.is_empty());
    assert!(
        catalog
            .device("zebra-zd421-203")
            .unwrap()
            .quirks
            .feed_after_reload
    );
    let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "feed")
        .with_faults(vec![Fault::PaperOutAfterLabels(1)]);
    let provider = SimProvider::new();
    provider.add(device.clone());
    let feeds = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let manager = Manager::builder()
        .data_dir(directory.path())
        .catalog(catalog)
        .driver(Arc::new(reyin_driver_zpl::ZplDriver))
        .transport(Arc::new(FeedFailureProvider {
            inner: provider,
            feeds: feeds.clone(),
        }))
        .build()
        .await
        .unwrap();
    let info = manager
        .discover(Duration::from_millis(50))
        .await
        .unwrap()
        .remove(0);
    let printer = manager.printer(&info.id).await.unwrap();
    let job = printer
        .submit(
            Document::Bytes {
                format: DocumentFormat::Png,
                data: reyin_fixtures::input("gradient_400x300.png").into(),
            },
            PrintOptions {
                copies: Some(3),
                media_size: Some(MediaSize {
                    width: Um::from_mm(20),
                    length: Some(Um::from_mm(10)),
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    until(&job, JobState::Paused).await;
    device.power_off();
    device.reload_media();
    device.replug(false);
    assert!(job.resume(ResumeFrom::FirstUnconfirmed).await.is_err());
    let info = job.info().await.unwrap();
    assert_eq!(info.state, JobState::Paused);
    assert!(matches!(
        info.pause_reason,
        Some(reyin_core::PauseReason::NeedsUser { .. })
    ));
    tokio::time::advance(Duration::from_secs(10)).await;
    let _ = job.info().await.unwrap();
    assert_eq!(feeds.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        device
            .timeline()
            .iter()
            .filter(|event| matches!(event, reyin_sim::SimEvent::BlankFed))
            .count(),
        1
    );
    assert_eq!(device.printed().len(), 1);
    assert_eq!(
        job.info().await.unwrap().labels_confirmed,
        1,
        "blank feed is not a confirmed job label"
    );
    manager.shutdown().await.unwrap();
}

// ---- Status robustness (driver review 2026-11-09: T1, T2, X1) ----

/// A clone that never answers `ESC ! ?` must not turn a good job into "Reconnecting":
/// with no status ever received it is confirmed by the drain deadline.
#[tokio::test(start_paused = true)]
async fn a_printer_that_never_answers_status_still_completes() {
    let rig = Rig::new(
        Protocol::Tspl,
        vec![Fault::DropReplies { probability: 1.0 }],
    )
    .await;
    let started = tokio::time::Instant::now();
    let job = rig.submit().await;
    until(&job, JobState::Completed).await;
    // Confirmed by the drain window (about 10 s here), never by the 60 s "link lost" path.
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "took {:?}",
        started.elapsed()
    );
    assert_rasters(&rig.device, 3);
    rig.manager.shutdown().await.unwrap();
}

/// A clone that appends CR LF to its status byte must not leave stale bytes that are
/// later read as a fault (0x0D = head open + paper out + ribbon out).
#[tokio::test(start_paused = true)]
async fn trailing_crlf_on_status_replies_does_not_fault_the_job() {
    let rig = Rig::new(
        Protocol::Tspl,
        vec![Fault::TrailingReplyBytes {
            bytes: vec![0x0D, 0x0A],
        }],
    )
    .await;
    let job = rig.submit_copies(5).await;
    until(&job, JobState::Completed).await;
    assert_rasters(&rig.device, 5);
    rig.manager.shutdown().await.unwrap();
}
