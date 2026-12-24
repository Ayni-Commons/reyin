//! Simulator-driven integration tests: the engine's "done when" (M2 demo)
//! plus the recovery-table rows that the engine implements, each against a
//! simulated printer.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt as _;
use reyin_core::{
    Document, DocumentFormat, Job, JobFilter, JobState, Language, Manager, MediaSize, PauseReason,
    PrintOptions, ResumeFrom, Um,
};
use reyin_driver_niimbot::NiimbotDriver;
use reyin_driver_zpl::ZplDriver;
use reyin_model::driver::Driver as _;
use reyin_sim::{Emulator, Fault, SimDevice, SimProvider};

use reyin_model::transport::TransportKind;

/// A manager wired to one simulated Zebra, plus the device itself.
struct Rig {
    manager: Manager,
    device: SimDevice,
    _dir: tempfile::TempDir,
}

async fn zpl_rig(faults: Vec<Fault>) -> Rig {
    let provider = SimProvider::new();
    let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "SN1").with_faults(faults);
    provider.add(device.clone());
    let dir = tempfile::tempdir().unwrap();
    let manager = Manager::builder()
        .data_dir(dir.path())
        .driver(Arc::new(ZplDriver))
        .transport(Arc::new(provider))
        // Long idle polling keeps the tests deterministic.
        .poll_intervals(Duration::from_secs(3600), Duration::from_secs(3600))
        .build()
        .await
        .unwrap();
    Rig {
        manager,
        device,
        _dir: dir,
    }
}

async fn discover_one(manager: &Manager) -> reyin_core::PrinterInfo {
    let mut found = manager.discover(Duration::from_millis(50)).await.unwrap();
    assert_eq!(found.len(), 1, "exactly one simulated printer");
    found.remove(0)
}

/// A 400×300 greyscale PNG at 203 dpi ≈ 50×37.5 mm.
fn gradient_png() -> Vec<u8> {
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

fn stock(options: PrintOptions) -> reyin_model::media::MediaProfile {
    reyin_model::media::MediaProfile {
        schema_version: 1,
        id: reyin_model::ids::ProfileId("test-stock".into()),
        name: "Test stock".into(),
        kind: reyin_model::media::MediaKind::DieCut,
        size: label_options().media_size.unwrap(),
        gap_or_mark: None,
        labels_across: 1,
        column_gap: Um(0),
        corner_radius: Um(0),
        margins: Default::default(),
        dpi: reyin_model::media::DpiChoice::UsePrinter,
        options,
        pinned_printer: None,
        vendor_code: None,
    }
}

async fn submit_two_labels(printer: &reyin_core::Printer) -> Job {
    printer
        .submit(
            Document::Bytes {
                format: DocumentFormat::Png,
                data: gradient_png().into(),
            },
            PrintOptions {
                copies: Some(2),
                ..label_options()
            },
        )
        .await
        .unwrap()
}

async fn submit_png(printer: &reyin_core::Printer) -> Job {
    printer
        .submit(
            Document::Bytes {
                format: DocumentFormat::Png,
                data: gradient_png().into(),
            },
            label_options(),
        )
        .await
        .unwrap()
}

/// The M2 demo: a PNG prints end to end on the simulated Zebra over the
/// simulated transport, with per-label confirmation via the batch counter.
#[tokio::test(start_paused = true)]
async fn png_prints_end_to_end_on_the_simulator() {
    let rig = zpl_rig(vec![]).await;
    let info = discover_one(&rig.manager).await;
    assert_eq!(info.profile_id, "zebra-zd421-203");
    let printer = rig.manager.printer(&info.id).await.unwrap();
    let job = submit_png(&printer).await;

    let done = job.wait().await.unwrap();
    assert_eq!(done.state, JobState::Completed);
    assert_eq!(done.labels_total, Some(1));
    assert_eq!(done.labels_sent, 1);
    assert_eq!(done.labels_confirmed, 1);

    let pages = rig.device.printed();
    assert_eq!(pages.len(), 1, "one label physically printed");
    assert_eq!(pages[0].width, Um::from_mm(100).to_dots(203).0);
    assert_eq!(pages[0].length, Um::from_mm(150).to_dots(203).0);
    let black: u64 = pages[0]
        .raster
        .iter()
        .map(|b| u64::from(b.count_ones()))
        .sum();
    assert!(black > 0, "the label is not blank");
}

/// Native copies (ZPL is `BatchCounter`): one emitted page, three printed
/// labels, progress tracked per label.
#[tokio::test(start_paused = true)]
async fn native_copies_track_per_label() {
    let rig = zpl_rig(vec![]).await;
    let info = discover_one(&rig.manager).await;
    let printer = rig.manager.printer(&info.id).await.unwrap();
    let job = printer
        .submit(
            Document::Bytes {
                format: DocumentFormat::Png,
                data: gradient_png().into(),
            },
            PrintOptions {
                copies: Some(3),
                ..label_options()
            },
        )
        .await
        .unwrap();
    let done = job.wait().await.unwrap();
    assert_eq!(done.state, JobState::Completed);
    assert_eq!(done.labels_total, Some(3));
    assert_eq!(done.labels_sent, 3);
    assert_eq!(done.labels_confirmed, 3);
    assert_eq!(rig.device.printed().len(), 3, "^PQ3 prints three labels");
}

/// A raw ZPL job streams through `JobEncoder::raw` untouched.
#[tokio::test(start_paused = true)]
async fn raw_zpl_streams_through() {
    let rig = zpl_rig(vec![]).await;
    let info = discover_one(&rig.manager).await;
    let printer = rig.manager.printer(&info.id).await.unwrap();
    let job = printer
        .submit(
            Document::Bytes {
                format: DocumentFormat::Raw(Language::Zpl),
                data: b"^XA^PW8^LL1^FO0,0^GFA,1,1,1,F0^FS^XZ".to_vec().into(),
            },
            label_options(),
        )
        .await
        .unwrap();
    let done = job.wait().await.unwrap();
    assert_eq!(done.state, JobState::Completed);
    let pages = rig.device.printed();
    assert_eq!(pages.len(), 1);
    assert_eq!(&*pages[0].raster, &[0xF0]);
}

/// A raw job in the wrong language is rejected before queueing.
#[tokio::test(start_paused = true)]
async fn raw_in_the_wrong_language_is_rejected() {
    let rig = zpl_rig(vec![]).await;
    let info = discover_one(&rig.manager).await;
    let printer = rig.manager.printer(&info.id).await.unwrap();
    let result = printer
        .submit(
            Document::Bytes {
                format: DocumentFormat::Raw(Language::Epl),
                data: b"N\n".to_vec().into(),
            },
            label_options(),
        )
        .await;
    let err = match result {
        Ok(_) => panic!("language mismatch must be rejected"),
        Err(e) => e,
    };
    assert_eq!(err.code, reyin_core::ErrorCode::EUnsupportedFormat);
}

/// Media empty mid-job pauses with `Printer{media-empty}`; reloading and
/// resuming finishes the job (policy `ask` waits for the user).
#[tokio::test(start_paused = true)]
async fn media_empty_pauses_then_resumes() {
    // Paper runs out after the first of two labels: the second stays in the
    // printer's buffer until media is reloaded.
    let rig = zpl_rig(vec![Fault::PaperOutAfterLabels(1)]).await;
    let info = discover_one(&rig.manager).await;
    let printer = rig.manager.printer(&info.id).await.unwrap();
    let job = submit_two_labels(&printer).await;

    wait_until(&job, JobState::Paused).await;
    let info = job.info().await.unwrap();
    assert!(
        matches!(
            &info.pause_reason,
            Some(PauseReason::Printer { reasons })
                if reasons.contains(&reyin_model::status::StateReason::MediaEmpty)
        ),
        "media-empty pause, got {:?}",
        info.pause_reason
    );
    assert_eq!(info.labels_sent, 2);
    assert_eq!(
        info.labels_confirmed, 1,
        "label 1 printed, label 2 is in doubt"
    );

    rig.device.reload_media();
    job.resume(ResumeFrom::FirstUnconfirmed).await.unwrap();
    let done = job.wait().await.unwrap();
    assert_eq!(done.state, JobState::Completed);
    assert_eq!(done.labels_confirmed, 2);
    assert_eq!(rig.device.printed().len(), 2);
    assert_eq!(
        rig.device
            .timeline()
            .iter()
            .filter(|entry| matches!(entry, reyin_sim::SimEvent::BlankFed))
            .count(),
        1
    );
}

/// A power loss discards native copies. Resume must re-encode the remaining
/// label, rather than confuse a label index with a source-page index.
#[tokio::test(start_paused = true)]
async fn lost_native_buffer_reencodes_only_the_remainder() {
    let rig = zpl_rig(vec![Fault::PaperOutAfterLabels(1)]).await;
    let info = discover_one(&rig.manager).await;
    let printer = rig.manager.printer(&info.id).await.unwrap();
    let job = submit_two_labels(&printer).await;
    wait_until(&job, JobState::Paused).await;
    let first = rig.device.printed()[0].raster.clone();
    rig.device.power_off();
    rig.device.reload_media();
    rig.device.replug(false);
    job.resume(ResumeFrom::FirstUnconfirmed).await.unwrap();
    let done = job.wait().await.unwrap();
    assert_eq!(done.state, JobState::Completed);
    assert_eq!(done.labels_confirmed, 2);
    let printed = rig.device.printed();
    assert_eq!(printed.len(), 2);
    assert_eq!(printed[1].raster, first);
}

/// The recovery table: any non-terminal job can be canceled.
#[tokio::test(start_paused = true)]
async fn paused_job_is_canceled() {
    let rig = zpl_rig(vec![Fault::PaperOutAfterLabels(1)]).await;
    let info = discover_one(&rig.manager).await;
    let printer = rig.manager.printer(&info.id).await.unwrap();
    let job = submit_two_labels(&printer).await;
    wait_until(&job, JobState::Paused).await;

    job.cancel().await.unwrap();
    let done = job.wait().await.unwrap();
    assert_eq!(done.state, JobState::Canceled);
    rig.device.reload_media();
    // A canceled buffered copy must not become a ghost label on reload.
    assert_eq!(rig.device.printed().len(), 1);
}

/// Hold at submit, release later.
#[tokio::test(start_paused = true)]
async fn hold_and_release() {
    let rig = zpl_rig(vec![]).await;
    let info = discover_one(&rig.manager).await;
    let printer = rig.manager.printer(&info.id).await.unwrap();
    let job = printer
        .submit_with(reyin_core::SubmitRequest {
            document: Document::Bytes {
                format: DocumentFormat::Png,
                data: gradient_png().into(),
            },
            options: label_options(),
            title: "held".into(),
            origin: reyin_core::JobOrigin::Api,
            hold: true,
            reprint_safe: false,
            contains_secrets: false,
            render_time: None,
            untrusted_values: false,
            value_source: Default::default(),
        })
        .await
        .unwrap();
    assert_eq!(job.info().await.unwrap().state, JobState::Held);
    job.release().await.unwrap();
    assert_eq!(job.wait().await.unwrap().state, JobState::Completed);
}

/// Cable pull mid-job: reconnect on the same device, resume at the first
/// unconfirmed label.
#[tokio::test(start_paused = true)]
async fn unplug_reconnects_and_resumes() {
    let rig = zpl_rig(vec![Fault::UnplugAt {
        after_bytes: 0,
        replug_after: Some(Duration::from_millis(300)),
        new_port: false,
    }])
    .await;
    let info = discover_one(&rig.manager).await;
    let printer = rig.manager.printer(&info.id).await.unwrap();
    let job = printer
        .submit(
            Document::Bytes {
                format: DocumentFormat::Png,
                data: gradient_png().into(),
            },
            PrintOptions {
                copies: Some(2),
                ..label_options()
            },
        )
        .await
        .unwrap();

    // The job reconnects (write retries: 0.5 s + 1 s + 2 s), the device comes
    // back after 300 ms, discovery reports it and the actor reopens.
    let done = job.wait().await.unwrap();
    assert_eq!(done.state, JobState::Completed);
    assert_eq!(done.labels_confirmed, 2);
}

/// A host restart pauses a running job with `host-restarted`; after reload,
/// a resume prints the remaining labels (here: all of them).
#[tokio::test(start_paused = true)]
async fn restart_pauses_then_resumes() {
    let provider = SimProvider::new();
    let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "SN2")
        .with_faults(vec![Fault::PaperOutAfterLabels(1)]);
    provider.add(device.clone());
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().to_path_buf();
    let manager = Manager::builder()
        .data_dir(&data_dir)
        .driver(Arc::new(ZplDriver))
        .transport(Arc::new(provider.clone()))
        .poll_intervals(Duration::from_secs(3600), Duration::from_secs(3600))
        .build()
        .await
        .unwrap();
    let info = {
        let mut found = manager.discover(Duration::from_millis(50)).await.unwrap();
        found.remove(0)
    };
    let printer = manager.printer(&info.id).await.unwrap();
    let job = submit_png(&printer).await;
    wait_until(&job, JobState::Paused).await;
    manager.shutdown().await.unwrap();

    // Restart against the same journal.
    let manager = Manager::builder()
        .data_dir(&data_dir)
        .driver(Arc::new(ZplDriver))
        .transport(Arc::new(provider))
        .poll_intervals(Duration::from_secs(3600), Duration::from_secs(3600))
        .build()
        .await
        .unwrap();
    // A cleanly paused job survives the restart as-is (only jobs found in
    // `processing`/`reconnecting` become `host-restarted`).
    let reloaded = manager.job(&job.id()).await.unwrap().info().await.unwrap();
    assert_eq!(reloaded.state, JobState::Paused);
    assert!(matches!(
        reloaded.pause_reason,
        Some(PauseReason::Printer { .. })
    ));

    device.reload_media();
    // The old handle belongs to the dead manager; use the new one.
    let job = manager.job(&job.id()).await.unwrap();
    job.resume(ResumeFrom::FirstUnconfirmed).await.unwrap();
    let done = job.wait().await.unwrap();
    assert_eq!(done.state, JobState::Completed);
}

/// After a restart nothing prints until a person acts. A job left pending behind a
/// paused one does not start when the paused job expires to `held` at the next start
/// (paused for longer than the expiry while the app was closed, paper reloaded): it is
/// held with `host-restarted` and prints only once released.
#[tokio::test(start_paused = true)]
async fn restart_holds_pending_jobs_until_released() {
    let provider = SimProvider::new();
    let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "SN2B")
        .with_faults(vec![Fault::PaperOutAfterLabels(1)]);
    provider.add(device.clone());
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().to_path_buf();
    let build = |provider: SimProvider| {
        Manager::builder()
            .data_dir(&data_dir)
            .driver(Arc::new(ZplDriver))
            .transport(Arc::new(provider))
            .poll_intervals(Duration::from_secs(3600), Duration::from_secs(3600))
            .build()
    };
    let manager = build(provider.clone()).await.unwrap();
    let info = discover_one(&manager).await;
    let printer = manager.printer(&info.id).await.unwrap();
    let paused = submit_png(&printer).await;
    wait_until(&paused, JobState::Paused).await;
    let queued = submit_png(&printer).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(queued.info().await.unwrap().state, JobState::Pending);
    manager.shutdown().await.unwrap();

    // While the app is closed: the pause runs past its expiry and the paper is reloaded.
    rusqlite::Connection::open(data_dir.join("journal.sqlite"))
        .unwrap()
        .execute(
            "UPDATE jobs SET expires_at = ?1 WHERE id = ?2",
            rusqlite::params![
                (time::OffsetDateTime::now_utc() - time::Duration::hours(25)).unix_timestamp(),
                paused.id().0.to_string()
            ],
        )
        .unwrap();
    device.reload_media();
    let printed = device.printed().len();

    let manager = build(provider).await.unwrap();
    // The app looks for printers at start, as the desktop app does.
    discover_one(&manager).await;
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert_eq!(device.printed().len(), printed, "nothing printed");
    let expired = manager
        .job(&paused.id())
        .await
        .unwrap()
        .info()
        .await
        .unwrap();
    assert_eq!(expired.state, JobState::Held);
    assert_eq!(expired.pause_reason, Some(PauseReason::Expired));
    let queued = manager.job(&queued.id()).await.unwrap();
    let info = queued.info().await.unwrap();
    assert_eq!(info.state, JobState::Held, "nothing starts by itself");
    assert_eq!(info.pause_reason, Some(PauseReason::HostRestarted));

    // The person's release is the act that prints it.
    queued.release().await.unwrap();
    assert_eq!(queued.wait().await.unwrap().state, JobState::Completed);
    assert_eq!(device.printed().len(), printed + 1);
}

/// Secrets are never written to the spool; a restart holds the job.
#[tokio::test(start_paused = true)]
async fn secrets_stay_in_memory_and_hold_on_restart() {
    let provider = SimProvider::new();
    let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "SN3")
        .with_faults(vec![Fault::PaperOutAfterLabels(1)]);
    provider.add(device.clone());
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().to_path_buf();
    let manager = Manager::builder()
        .data_dir(&data_dir)
        .driver(Arc::new(ZplDriver))
        .transport(Arc::new(provider.clone()))
        .poll_intervals(Duration::from_secs(3600), Duration::from_secs(3600))
        .build()
        .await
        .unwrap();
    let info = {
        let mut found = manager.discover(Duration::from_millis(50)).await.unwrap();
        found.remove(0)
    };
    let printer = manager.printer(&info.id).await.unwrap();
    let job = printer
        .submit_with(reyin_core::SubmitRequest {
            document: Document::Bytes {
                format: DocumentFormat::Png,
                data: gradient_png().into(),
            },
            options: label_options(),
            title: "secret".into(),
            origin: reyin_core::JobOrigin::Api,
            hold: false,
            reprint_safe: false,
            contains_secrets: true,
            render_time: None,
            untrusted_values: false,
            value_source: Default::default(),
        })
        .await
        .unwrap();
    wait_until(&job, JobState::Paused).await;
    // No spool directory was created for this job.
    assert!(
        !data_dir.join("spool").join(job.id().to_string()).exists(),
        "secrets must never touch the spool"
    );
    manager.shutdown().await.unwrap();

    let manager = Manager::builder()
        .data_dir(&data_dir)
        .driver(Arc::new(ZplDriver))
        .transport(Arc::new(provider))
        .poll_intervals(Duration::from_secs(3600), Duration::from_secs(3600))
        .build()
        .await
        .unwrap();
    let reloaded = manager.job(&job.id()).await.unwrap().info().await.unwrap();
    assert_eq!(reloaded.state, JobState::Held);
    assert_eq!(reloaded.pause_reason, Some(PauseReason::SecretsNotRetained));
}

/// The Niimbot's interactive request/reply walk, end to end: bands are pushed
/// into the encoder, `next_step` drives the wire, and the page counter
/// confirms the label.
#[tokio::test(start_paused = true)]
async fn niimbot_interactive_walk_completes() {
    let provider = SimProvider::new();
    let device = SimDevice::new(Emulator::Niimbot, "niimbot-b1", "NB1");
    provider.add(device.clone());
    let dir = tempfile::tempdir().unwrap();
    let manager = Manager::builder()
        .data_dir(dir.path())
        .driver(Arc::new(NiimbotDriver))
        .transport(Arc::new(provider))
        .poll_intervals(Duration::from_secs(3600), Duration::from_secs(3600))
        .build()
        .await
        .unwrap();
    let info = manager
        .add_manual(
            reyin_model::transport::DeviceAddress {
                kind: TransportKind::Sim,
                address: device.address(),
            },
            "niimbot-b1",
        )
        .await
        .unwrap();
    let printer = manager.printer(&info.id).await.unwrap();
    let job = printer
        .submit(
            Document::Bytes {
                format: DocumentFormat::Png,
                data: reyin_fixtures::input("gradient_400x300.png").into(),
            },
            PrintOptions {
                media_size: Some(MediaSize {
                    width: Um::from_mm(50),
                    length: Some(Um::from_mm(30)),
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    let done = job.wait().await.unwrap();
    assert_eq!(done.state, JobState::Completed);
    assert_eq!(done.labels_confirmed, 1);
    assert_eq!(device.printed().len(), 1);
}

/// Two printers run jobs in parallel on a multi-thread runtime; the event
/// stream reports progress.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_printers_print_in_parallel() {
    let provider = SimProvider::new();
    let a = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "PA1");
    let b = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "PB1");
    provider.add(a.clone());
    provider.add(b.clone());
    let dir = tempfile::tempdir().unwrap();
    let manager = Manager::builder()
        .data_dir(dir.path())
        .driver(Arc::new(ZplDriver))
        .transport(Arc::new(provider))
        .poll_intervals(Duration::from_secs(3600), Duration::from_secs(3600))
        .build()
        .await
        .unwrap();
    let infos = manager.discover(Duration::from_millis(50)).await.unwrap();
    assert_eq!(infos.len(), 2);
    let mut jobs = Vec::new();
    for info in &infos {
        let printer = manager.printer(&info.id).await.unwrap();
        jobs.push(submit_png(&printer).await);
    }
    for job in &jobs {
        let done = job.wait().await.unwrap();
        assert_eq!(done.state, JobState::Completed);
    }
    assert_eq!(a.printed().len(), 1);
    assert_eq!(b.printed().len(), 1);

    // The durable record lists both jobs.
    let all = manager
        .jobs(JobFilter {
            states: vec![JobState::Completed],
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(all.len(), 2);
    manager.shutdown().await.unwrap();
}

/// Wait (via the bus) until a job reaches `state`.
async fn wait_until(job: &Job, state: JobState) {
    let events = job.events();
    futures_util::pin_mut!(events);
    loop {
        let info = job.info().await.unwrap();
        if info.state == state {
            return;
        }
        if info.state.is_terminal() {
            panic!("job reached {:?} while waiting for {state:?}", info.state);
        }
        let _ = events.next().await;
    }
}

/// A restarted printer has discarded the native-copy buffer. A zero remaining
/// counter on its new connection must not falsely confirm discarded labels.
#[tokio::test(start_paused = true)]
async fn lost_native_copy_buffer_replays_only_unconfirmed_remainder() {
    let provider = SimProvider::new();
    let old = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "buffer-loss")
        .with_faults(vec![Fault::PaperOutAfterLabels(1)]);
    provider.add(old.clone());
    let dir = tempfile::tempdir().unwrap();
    let manager = Manager::builder()
        .data_dir(dir.path())
        .driver(Arc::new(ZplDriver))
        .transport(Arc::new(provider))
        .build()
        .await
        .unwrap();
    let info = discover_one(&manager).await;
    let printer = manager.printer(&info.id).await.unwrap();
    let job = submit_two_labels(&printer).await;
    wait_until(&job, JobState::Paused).await;
    assert_eq!(job.info().await.unwrap().labels_confirmed, 1);
    manager.shutdown().await.unwrap();

    let replacement = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "buffer-loss");
    let provider = SimProvider::new();
    provider.add(replacement.clone());
    let manager = Manager::builder()
        .data_dir(dir.path())
        .driver(Arc::new(ZplDriver))
        .transport(Arc::new(provider))
        .build()
        .await
        .unwrap();
    manager.discover(Duration::from_millis(50)).await.unwrap();
    let job = manager.job(&job.id()).await.unwrap();
    job.resume(ResumeFrom::FirstUnconfirmed).await.unwrap();
    let done = job.wait().await.unwrap();
    assert_eq!(done.labels_sent, 2);
    assert_eq!(done.labels_confirmed, 2);
    assert_eq!(old.printed().len(), 1);
    assert_eq!(replacement.printed().len(), 1, "replay one remaining copy");
    assert_eq!(old.printed()[0].raster, replacement.printed()[0].raster);
    manager.shutdown().await.unwrap();
}

#[cfg(feature = "templates")]
#[tokio::test(start_paused = true)]
async fn label_copies_resolve_once_and_continue_journaled_counter_steps() {
    use reyin_model::label::Element;
    let rig = zpl_rig(vec![]).await;
    let info = discover_one(&rig.manager).await;
    let printer = rig.manager.printer(&info.id).await.unwrap();
    let mut doc = reyin_templates::builtin::get("builtin:asset-tag").unwrap();
    for el in &mut doc.elements {
        if let Element::Counter(c) = el {
            c.step = 3;
        }
    }
    let record = reyin_templates::builtin::sample("builtin:asset-tag").unwrap();
    let mut texts = Vec::new();
    for copies in [2, 1] {
        let job = printer
            .submit_with(reyin_core::SubmitRequest {
                document: Document::Label {
                    doc: Box::new(doc.clone()),
                    data: vec![record.clone()],
                },
                options: PrintOptions {
                    copies: Some(copies),
                    ..Default::default()
                },
                hold: true,
                title: String::new(),
                origin: reyin_core::JobOrigin::Api,
                reprint_safe: false,
                contains_secrets: false,
                render_time: None,
                untrusted_values: false,
                value_source: Default::default(),
            })
            .await
            .unwrap();
        let bytes = std::fs::read(
            rig._dir
                .path()
                .join("spool")
                .join(job.id().to_string())
                .join("document.bin"),
        )
        .unwrap();
        let docs: Vec<reyin_model::label::LabelDocument> = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(docs.len(), copies as usize);
        for d in docs {
            for el in d.elements {
                if let Element::Text(t) = el
                    && t.common.id == "seq-no"
                {
                    texts.push(t.text);
                }
            }
        }
        job.release().await.unwrap();
        let done = job.wait().await.unwrap();
        assert_eq!(done.state, JobState::Completed);
        assert_eq!(done.labels_total, Some(copies));
        assert_eq!(done.labels_confirmed, copies);
    }
    assert_eq!(texts, ["SEQ-000001", "SEQ-000004", "SEQ-000007"]);
    assert_eq!(rig.device.printed().len(), 3);
}

#[cfg(feature = "templates")]
#[tokio::test(start_paused = true)]
async fn label_secret_binding_automatically_avoids_the_spool() {
    let rig = zpl_rig(vec![]).await;
    let info = discover_one(&rig.manager).await;
    let printer = rig.manager.printer(&info.id).await.unwrap();
    let document = Document::Label {
        doc: Box::new(reyin_templates::builtin::get("builtin:password").unwrap()),
        data: vec![reyin_templates::builtin::sample("builtin:password").unwrap()],
    };
    let req = reyin_core::SubmitRequest {
        document,
        options: Default::default(),
        title: String::new(),
        origin: reyin_core::JobOrigin::Api,
        hold: true,
        reprint_safe: false,
        contains_secrets: false,
        render_time: None,
        untrusted_values: false,
        value_source: Default::default(),
    };
    assert!(!req.contains_secrets);
    let job = printer.submit_with(req).await.unwrap();
    assert!(
        !rig._dir
            .path()
            .join("spool")
            .join(job.id().to_string())
            .exists()
    );
    job.release().await.unwrap();
    assert_eq!(job.wait().await.unwrap().state, JobState::Completed);
}

#[cfg(feature = "templates")]
#[tokio::test(start_paused = true)]
async fn label_recovery_reuses_the_counter_snapshot_byte_for_byte() {
    async fn submit(printer: &reyin_core::Printer) -> Job {
        printer
            .submit(
                Document::Label {
                    doc: Box::new(reyin_templates::builtin::get("builtin:asset-tag").unwrap()),
                    data: vec![reyin_templates::builtin::sample("builtin:asset-tag").unwrap()],
                },
                PrintOptions {
                    copies: Some(2),
                    ..Default::default()
                },
            )
            .await
            .unwrap()
    }
    let control = zpl_rig(vec![]).await;
    let info = discover_one(&control.manager).await;
    let printer = control.manager.printer(&info.id).await.unwrap();
    assert_eq!(
        submit(&printer).await.wait().await.unwrap().state,
        JobState::Completed
    );
    let expected: Vec<_> = control
        .device
        .printed()
        .into_iter()
        .map(|p| p.raster)
        .collect();

    let rig = zpl_rig(vec![Fault::PaperOutAfterLabels(1)]).await;
    let info = discover_one(&rig.manager).await;
    let printer = rig.manager.printer(&info.id).await.unwrap();
    let job = submit(&printer).await;
    wait_until(&job, JobState::Paused).await;
    rig.device.power_off();
    rig.device.reload_media();
    rig.device.replug(false);
    job.resume(ResumeFrom::FirstUnconfirmed).await.unwrap();
    let done = job.wait().await.unwrap();
    assert_eq!(done.state, JobState::Completed);
    assert_eq!(done.labels_confirmed, 2);
    let actual: Vec<_> = rig.device.printed().into_iter().map(|p| p.raster).collect();
    assert_eq!(actual, expected);
}

#[cfg(feature = "templates")]
#[tokio::test(start_paused = true)]
async fn label_options_follow_printer_media_template_job_precedence() {
    let rig = zpl_rig(vec![]).await;
    let info = discover_one(&rig.manager).await;
    let printer = rig.manager.printer(&info.id).await.unwrap();
    printer
        .apply_settings(&PrintOptions {
            darkness_pct: Some(10),
            ..label_options()
        })
        .await
        .unwrap();
    let mut doc = reyin_templates::builtin::get("builtin:asset-tag").unwrap();
    printer
        .set_media(
            reyin_model::options::Roll::Main,
            stock(PrintOptions {
                darkness_pct: Some(40),
                ..Default::default()
            }),
        )
        .await
        .unwrap();
    for (template_darkness, job_darkness, expected) in [
        (None, None, 40),
        (Some(80), None, 80),
        (Some(80), Some(60), 60),
    ] {
        doc.print_defaults.darkness_pct = template_darkness;
        let req = reyin_core::SubmitRequest {
            document: Document::Label {
                doc: Box::new(doc.clone()),
                data: vec![reyin_templates::builtin::sample("builtin:asset-tag").unwrap()],
            },
            options: PrintOptions {
                darkness_pct: job_darkness,
                ..Default::default()
            },
            title: String::new(),
            origin: reyin_core::JobOrigin::Api,
            hold: true,
            reprint_safe: false,
            contains_secrets: false,
            render_time: None,
            untrusted_values: false,
            value_source: Default::default(),
        };
        let job = printer.submit_with(req).await.unwrap();
        let conn = rusqlite::Connection::open(rig._dir.path().join("journal.sqlite")).unwrap();
        let json: String = conn
            .query_row(
                "SELECT options_json FROM jobs WHERE id=?1",
                [job.id().to_string()],
                |r| r.get(0),
            )
            .unwrap();
        let stored: PrintOptions = serde_json::from_str(&json).unwrap();
        assert_eq!(stored.darkness_pct, Some(expected));
        assert!(
            stored.resolution.is_some(),
            "capability defaults must be pinned too"
        );
        job.cancel().await.unwrap();
    }
}

#[tokio::test(start_paused = true)]
async fn assigned_stock_supplies_geometry_without_duplicate_job_options() {
    let rig = zpl_rig(vec![]).await;
    let info = discover_one(&rig.manager).await;
    let printer = rig.manager.printer(&info.id).await.unwrap();
    printer
        .set_media(reyin_model::options::Roll::Main, stock(Default::default()))
        .await
        .unwrap();
    let job = printer
        .submit(
            Document::Bytes {
                format: DocumentFormat::Png,
                data: gradient_png().into(),
            },
            Default::default(),
        )
        .await
        .unwrap();
    assert_eq!(job.wait().await.unwrap().state, JobState::Completed);
    assert_eq!(
        rig.device.printed()[0].width,
        Um::from_mm(100).to_dots(203).0
    );
}

#[tokio::test(start_paused = true)]
async fn printer_controls_validate_options_and_round_trip_media() {
    let rig = zpl_rig(vec![]).await;
    let info = discover_one(&rig.manager).await;
    let printer = rig.manager.printer(&info.id).await.unwrap();
    assert_eq!(printer.id(), &info.id);
    assert_eq!(printer.info().await.unwrap().profile_id, info.profile_id);
    assert!(
        printer
            .capabilities()
            .await
            .unwrap()
            .resolutions
            .iter()
            .any(|d| d.x == 203)
    );
    assert_eq!(
        printer.status().await.unwrap().state,
        reyin_model::status::PrinterState::Idle
    );
    assert!(
        printer
            .active_media(reyin_model::options::Roll::Main)
            .await
            .is_none()
    );
    let media = stock(Default::default());
    printer
        .set_media(reyin_model::options::Roll::Main, media.clone())
        .await
        .unwrap();
    assert_eq!(
        printer.active_media(reyin_model::options::Roll::Main).await,
        Some(media)
    );
    let err = printer
        .apply_settings(&PrintOptions {
            darkness_pct: Some(101),
            ..label_options()
        })
        .await
        .unwrap_err();
    assert_eq!(err.code, reyin_core::ErrorCode::EUnsupportedOption);
    printer
        .apply_settings(&PrintOptions {
            darkness_pct: Some(50),
            ..label_options()
        })
        .await
        .unwrap();
    assert!(printer.calibrate().await.is_ok());
    use reyin_model::options::MediaTracking;
    assert!(printer.calibrate_for(MediaTracking::Gap).await.is_ok());
    // Both reached the emulated Zebra as `~JC`.
    let calibrations = rig
        .device
        .timeline()
        .iter()
        .filter(|event| **event == reyin_sim::SimEvent::Calibrated)
        .count();
    assert_eq!(calibrations, 2);
    let err = printer
        .calibrate_for(MediaTracking::Continuous)
        .await
        .unwrap_err();
    assert_eq!(err.code, reyin_core::ErrorCode::EUnsupportedOption);
    assert!(printer.identify().await.is_ok());
    assert!(rig.manager.printers().await.iter().any(|p| p.id == info.id));
}

/// Calibration, identify and settings write to the device, so they are refused (retryable
/// busy) while a multi-page job prints and are never run at a checkpoint between its pages.
#[tokio::test(start_paused = true)]
async fn device_commands_are_refused_while_a_job_prints() {
    let rig = zpl_rig(vec![]).await;
    // Labels print only as the device clock advances, which this test never does, so the
    // three-page job stays in progress.
    let rig = Rig {
        device: rig.device.with_print_speed(1),
        ..rig
    };
    let info = discover_one(&rig.manager).await;
    let printer = rig.manager.printer(&info.id).await.unwrap();
    let job = printer
        .submit(
            Document::Bytes {
                format: DocumentFormat::Png,
                data: gradient_png().into(),
            },
            PrintOptions {
                copies: Some(3),
                ..label_options()
            },
        )
        .await
        .unwrap();
    while job.info().await.unwrap().state != JobState::Processing {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // The job keeps streaming its own pages while the refused calls run, so the byte count
    // is no measure. Look instead for the exact command bytes the driver would send.
    let baseline = rig.device.received_bytes().len();
    let driver = ZplDriver;
    let profile = reyin_profiles::Catalog::builtin()
        .device(rig.device.profile_id())
        .unwrap();
    let settings_options = PrintOptions {
        darkness_pct: Some(10),
        ..label_options()
    }
    .resolve(&driver.capabilities(profile))
    .unwrap();
    let (mut settings, mut calibrate, mut identify) = (vec![], vec![], vec![]);
    driver
        .settings_commands(profile, &settings_options, &mut settings)
        .unwrap();
    // The darkness command, as the driver writes it for these options.
    let sd = settings.windows(3).position(|w| w == b"~SD").unwrap();
    let sd_command = &settings[sd..sd + 5];
    driver.calibrate_commands(&mut calibrate).unwrap();
    driver.identify_commands(&mut identify).unwrap();
    let errors = [
        printer
            .calibrate_for(reyin_model::options::MediaTracking::Gap)
            .await
            .unwrap_err(),
        printer.identify().await.unwrap_err(),
        printer
            .apply_settings(&PrintOptions {
                darkness_pct: Some(10),
                ..Default::default()
            })
            .await
            .unwrap_err(),
    ];
    for err in errors {
        assert_eq!(err.code, reyin_core::ErrorCode::ETransportBusy);
        assert!(err.retryable, "{err:?}");
    }
    // Let the job write on, then look at everything received after the baseline.
    tokio::time::sleep(Duration::from_millis(50)).await;
    let received = rig.device.received_bytes();
    let after = &received[baseline..];
    let contains = |needle: &[u8]| after.windows(needle.len()).any(|w| w == needle);
    assert!(
        !contains(&calibrate),
        "no calibrate command reached the device"
    );
    assert!(!contains(&identify), "no identify label reached the device");
    assert!(
        !contains(sd_command),
        "no settings (darkness) command reached the device"
    );
    assert!(
        !rig.device
            .timeline()
            .contains(&reyin_sim::SimEvent::Calibrated),
        "nothing was calibrated"
    );
    job.cancel().await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn manual_registry_job_filters_events_and_forget_are_consistent() {
    let rig = zpl_rig(vec![]).await;
    let discovered = discover_one(&rig.manager).await;
    assert_eq!(
        rig.manager
            .add_manual(discovered.address.clone(), "missing-profile")
            .await
            .unwrap_err()
            .code,
        reyin_core::ErrorCode::EProfileNotFound
    );
    let mut events = rig.manager.events();
    let manual = rig
        .manager
        .add_manual(discovered.address.clone(), &discovered.profile_id)
        .await
        .unwrap();
    assert!(
        matches!(events.recv().await.unwrap(), reyin_core::Event::PrinterAdded { id } if id==manual.id)
    );
    assert_eq!(
        rig.manager
            .add_manual(discovered.address, &discovered.profile_id)
            .await
            .unwrap()
            .id,
        manual.id
    );
    let printer = rig.manager.printer(&manual.id).await.unwrap();
    let input = rig._dir.path().join("input.png");
    std::fs::write(&input, gradient_png()).unwrap();
    let held = |document| reyin_core::SubmitRequest {
        document,
        options: label_options(),
        title: "queued".into(),
        origin: reyin_core::JobOrigin::Cli,
        hold: true,
        reprint_safe: false,
        contains_secrets: false,
        render_time: None,
        untrusted_values: false,
        value_source: Default::default(),
    };
    let first = printer
        .submit_with(held(Document::File {
            format: None,
            path: input,
        }))
        .await
        .unwrap();
    let second = printer
        .submit_with(held(Document::Bytes {
            format: DocumentFormat::Raw(Language::Zpl),
            data: bytes::Bytes::from_static(b"^XA^XZ"),
        }))
        .await
        .unwrap();
    // Force a timestamp tie independently of wall-clock/submission timing.
    let conn = rusqlite::Connection::open(rig._dir.path().join("journal.sqlite")).unwrap();
    conn.execute(
        "UPDATE jobs SET created_at=1 WHERE printer_id=?1",
        [&manual.id.0],
    )
    .unwrap();
    assert!(first.hold().await.is_err());
    assert!(first.resume(ResumeFrom::FirstUnconfirmed).await.is_err());
    let filtered = rig
        .manager
        .jobs(JobFilter {
            printer: Some(manual.id.clone()),
            states: vec![JobState::Held],
            limit: 1,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(filtered.len(), 1);
    let (smaller, larger) = if first.id().to_string() < second.id().to_string() {
        (first.id(), second.id())
    } else {
        (second.id(), first.id())
    };
    let before = rig
        .manager
        .jobs(JobFilter {
            printer: Some(manual.id.clone()),
            states: vec![JobState::Held],
            before: Some(larger),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].id, smaller);
    let mut first_events = Box::pin(first.events());
    second.cancel().await.unwrap();
    first.cancel().await.unwrap();
    assert!(
        matches!(first_events.next().await.unwrap(), reyin_core::Event::JobCanceled { job } if job==first.id())
    );
    assert_eq!(first.wait().await.unwrap().state, JobState::Canceled);
    first.cancel().await.unwrap();
    assert!(first.release().await.is_err());
    rig.manager.forget(&manual.id).await.unwrap();
    assert!(
        rig.manager
            .jobs(JobFilter {
                printer: Some(manual.id.clone()),
                ..Default::default()
            })
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !rig.manager
            .printers()
            .await
            .iter()
            .any(|p| p.id == manual.id)
    );
    assert_eq!(
        rig.manager.job(&first.id()).await.err().unwrap().code,
        reyin_core::ErrorCode::EJobNotFound
    );
    assert_eq!(
        rig.manager.printer(&manual.id).await.err().unwrap().code,
        reyin_core::ErrorCode::EPrinterNotFound
    );
    assert!(rig.device.printed().is_empty());
}

#[tokio::test(start_paused = true)]
async fn pending_job_can_be_held_and_released_while_cover_blocks_the_queue() {
    let rig = zpl_rig(vec![Fault::CoverOpenAt {
        after_bytes: 0,
        duration: Duration::from_secs(3600),
    }])
    .await;
    let info = discover_one(&rig.manager).await;
    let printer = rig.manager.printer(&info.id).await.unwrap();
    let job = submit_png(&printer).await;
    assert_eq!(job.info().await.unwrap().state, JobState::Pending);
    job.hold().await.unwrap();
    assert_eq!(job.info().await.unwrap().state, JobState::Held);
    job.release().await.unwrap();
    assert_eq!(job.info().await.unwrap().state, JobState::Pending);
    rig.device.close_cover();
    assert_eq!(job.wait().await.unwrap().state, JobState::Completed);
    assert_eq!(rig.device.printed().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn pending_jobs_print_fifo_even_when_the_newer_job_is_ready() {
    let rig = zpl_rig(vec![Fault::CoverOpenAt {
        after_bytes: 0,
        duration: Duration::from_secs(3600),
    }])
    .await;
    let info = discover_one(&rig.manager).await;
    let printer = rig.manager.printer(&info.id).await.unwrap();
    let first = submit_png(&printer).await;
    let second = printer
        .submit(
            Document::Bytes {
                format: DocumentFormat::Png,
                data: gradient_png().into(),
            },
            PrintOptions {
                media_size: Some(MediaSize {
                    width: Um::from_mm(50),
                    length: Some(Um::from_mm(150)),
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    // Inject ordering keys: no wall-clock wait or ULID-randomness assumption.
    let conn = rusqlite::Connection::open(rig._dir.path().join("journal.sqlite")).unwrap();
    conn.execute(
        "UPDATE jobs SET created_at=1 WHERE id=?1",
        [first.id().to_string()],
    )
    .unwrap();
    conn.execute(
        "UPDATE jobs SET created_at=2 WHERE id=?1",
        [second.id().to_string()],
    )
    .unwrap();
    rig.device.close_cover();
    assert_eq!(first.wait().await.unwrap().state, JobState::Completed);
    assert_eq!(second.wait().await.unwrap().state, JobState::Completed);
    let pages = rig.device.printed();
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0].width, Um::from_mm(100).to_dots(203).0);
    assert_eq!(pages[1].width, Um::from_mm(50).to_dots(203).0);
}
