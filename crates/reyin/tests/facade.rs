//! Public facade tests execute only explicitly injected simulator providers.
#![allow(clippy::unwrap_used)]

#[test]
fn only_the_two_bluetooth_transports_need_the_permission() {
    use reyin::{TransportKind, Transports};
    assert!(Transports::is_bluetooth(TransportKind::Ble));
    assert!(Transports::is_bluetooth(TransportKind::BtClassic));
    assert!(!Transports::is_bluetooth(TransportKind::Usb));
    assert!(!Transports::is_bluetooth(TransportKind::Tcp));
    assert!(!Transports::is_bluetooth(TransportKind::Sim));
    // Construction is lazy; neither builder starts a provider here.
    let _with = reyin::manager_with(true);
    let _without = reyin::manager_with(false);
}

#[test]
fn registrations_match_enabled_implemented_features() {
    let drivers = reyin::Drivers::all();
    let expected = [
        cfg!(feature = "drivers-zpl"),
        cfg!(feature = "drivers-tspl"),
        cfg!(feature = "drivers-escpos"),
        cfg!(feature = "drivers-brother"),
        cfg!(feature = "drivers-dymo"),
        cfg!(feature = "drivers-epl"),
        cfg!(feature = "drivers-cpcl"),
        cfg!(feature = "drivers-niimbot"),
        cfg!(feature = "drivers-brother-pt"),
    ]
    .into_iter()
    .filter(|enabled| *enabled)
    .count();
    assert_eq!(drivers.len(), expected);
    let ids: std::collections::HashSet<_> = drivers.iter().map(|driver| driver.id()).collect();
    assert_eq!(ids.len(), drivers.len());
    if cfg!(feature = "drivers-brother-pt") {
        assert!(ids.contains(&"brother-pt"));
    }
    // Construction is lazy; never build this real-provider manager in tests.
    let _builder = reyin::manager();
    let providers = reyin::Transports::all();
    let expected = usize::from(cfg!(feature = "usb"))
        + usize::from(cfg!(feature = "tcp"))
        + usize::from(cfg!(feature = "sim"))
        + usize::from(cfg!(feature = "bluetooth"))
        + usize::from(cfg!(all(
            feature = "bluetooth",
            any(target_os = "linux", target_os = "macos", windows)
        )));
    assert_eq!(providers.len(), expected);
}

#[cfg(all(feature = "blocking", feature = "formats"))]
mod blocking {
    use reyin::{
        Document, DocumentFormat, JobState, MediaSize, PrintOptions, Um, blocking::Manager,
    };
    use reyin_sim::{Emulator, Fault, SimDevice, SimProvider};
    use std::{sync::Arc, time::Duration};

    fn builder(path: &std::path::Path, faults: Vec<Fault>) -> (reyin::ManagerBuilder, SimDevice) {
        let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "facade").with_faults(faults);
        let provider = SimProvider::new();
        provider.add(device.clone());
        (
            reyin::Manager::builder()
                .data_dir(path)
                .driver(Arc::new(reyin_driver_zpl::ZplDriver))
                .transport(Arc::new(provider)),
            device,
        )
    }
    fn document() -> Document {
        Document::Bytes {
            format: DocumentFormat::Png,
            data: reyin_fixtures::input("gradient_400x300.png").into(),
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
    fn printer(manager: &Manager) -> reyin::blocking::Printer {
        let info = manager
            .discover(Duration::from_millis(10))
            .unwrap()
            .remove(0);
        manager.printer(&info.id).unwrap()
    }
    #[test]
    fn printer_outlives_manager_and_shutdown_invalidates_handles() {
        let dir = tempfile::tempdir().unwrap();
        let (builder, device) = builder(dir.path(), vec![]);
        let manager = Manager::from_builder(builder).unwrap();
        let surviving = manager.clone();
        let printer = printer(&manager);
        drop(manager);
        let id = printer.submit(document(), options()).unwrap();
        assert_eq!(surviving.job_wait(&id).unwrap().state, JobState::Completed);
        assert_eq!(device.printed().len(), 3);
        assert!(printer.capabilities().is_ok());
        surviving.shutdown().unwrap();
        surviving.shutdown().unwrap();
        assert!(printer.status().is_err());
    }
    #[test]
    fn cancellation_progresses_while_another_caller_waits() {
        let dir = tempfile::tempdir().unwrap();
        let (builder, device) = builder(dir.path(), vec![Fault::PaperOutAfterLabels(1)]);
        let manager = Manager::from_builder(builder).unwrap();
        let events = manager.events().unwrap();
        let printer = printer(&manager);
        let id = printer.submit(document(), options()).unwrap();
        loop {
            if matches!(
                events.recv_timeout(Duration::from_secs(30)).unwrap(),
                reyin::Event::JobPaused { .. }
            ) {
                break;
            }
        }
        let waiting = manager.clone();
        let waiter = std::thread::spawn(move || waiting.job_wait(&id));
        assert!(printer.status().is_ok());
        manager.job_cancel(&id).unwrap();
        assert_eq!(waiter.join().unwrap().unwrap().state, JobState::Canceled);
        assert_eq!(device.printed().len(), 1);
        manager.shutdown().unwrap();
    }
    #[test]
    fn supplied_caller_runtime_is_overridden_for_both_tokio_flavors() {
        for multi_thread in [false, true] {
            let (result, output) = std::sync::mpsc::sync_channel(1);
            std::thread::spawn(move || {
                let dir = tempfile::tempdir().unwrap();
                let (builder, device) = builder(dir.path(), vec![]);
                let runtime = if multi_thread {
                    tokio::runtime::Builder::new_multi_thread()
                        .worker_threads(2)
                        .enable_all()
                        .build()
                        .unwrap()
                } else {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .unwrap()
                };
                let manager = runtime.block_on(async {
                    Manager::from_builder(builder.runtime(tokio::runtime::Handle::current()))
                        .unwrap()
                });
                drop(runtime);
                let printer = printer(&manager);
                assert_eq!(
                    printer.print(document(), options()).unwrap().state,
                    JobState::Completed
                );
                assert_eq!(device.printed().len(), 3);
                manager.shutdown().unwrap();
                result.send(()).unwrap();
            });
            output.recv_timeout(Duration::from_secs(30)).unwrap();
        }
    }
    #[test]
    fn bounded_wait_returns_none_for_a_held_job_and_the_job_survives() {
        let dir = tempfile::tempdir().unwrap();
        let (builder, _device) = builder(dir.path(), vec![]);
        let manager = Manager::from_builder(builder).unwrap();
        let printer = printer(&manager);
        let id = printer
            .submit_with(reyin::SubmitRequest {
                document: document(),
                options: options(),
                title: "Held".into(),
                origin: reyin::JobOrigin::Api,
                hold: true,
                reprint_safe: false,
                contains_secrets: false,
                render_time: None,
                untrusted_values: false,
                value_source: Default::default(),
            })
            .unwrap();
        // A held job never finishes by itself: the bounded wait must return.
        let started = std::time::Instant::now();
        let waited = manager
            .job_wait_timeout(&id, Duration::from_millis(200))
            .unwrap();
        assert!(waited.is_none(), "a held job has not finished");
        assert!(started.elapsed() < Duration::from_secs(5));
        // The job is untouched: release it and the same call now succeeds.
        manager.job_release(&id).unwrap();
        let done = manager
            .job_wait_timeout(&id, Duration::from_secs(30))
            .unwrap()
            .expect("released job completes");
        assert_eq!(done.state, JobState::Completed);
        manager.shutdown().unwrap();
    }
    #[test]
    fn print_timeout_returns_the_job_id_even_when_the_wait_gives_up() {
        let dir = tempfile::tempdir().unwrap();
        let (builder, device) = builder(dir.path(), vec![]);
        let manager = Manager::from_builder(builder).unwrap();
        let printer = printer(&manager);
        let (id, done) = printer
            .print_timeout(document(), options(), Duration::from_secs(30))
            .unwrap();
        assert_eq!(done.expect("finishes").state, JobState::Completed);
        assert!(!device.printed().is_empty());
        // The id is real: the snapshot is readable afterwards.
        assert_eq!(manager.job_info(&id).unwrap().state, JobState::Completed);
        manager.shutdown().unwrap();
    }
    #[test]
    fn printers_lists_known_printers_and_forget_removes_them() {
        let dir = tempfile::tempdir().unwrap();
        let (builder, _device) = builder(dir.path(), vec![]);
        let manager = Manager::from_builder(builder).unwrap();
        let found = manager
            .discover(Duration::from_millis(10))
            .unwrap()
            .remove(0);
        let known = manager.printers().unwrap();
        assert!(known.iter().any(|p| p.id == found.id));
        manager.forget(&found.id).unwrap();
        assert!(!manager.printers().unwrap().iter().any(|p| p.id == found.id));
        manager.shutdown().unwrap();
    }
    #[test]
    fn add_manual_rejects_an_unknown_profile() {
        let dir = tempfile::tempdir().unwrap();
        let (builder, _device) = builder(dir.path(), vec![]);
        let manager = Manager::from_builder(builder).unwrap();
        let err = manager
            .add_manual(
                reyin::DeviceAddress {
                    kind: reyin::TransportKind::Tcp,
                    address: "192.0.2.10:9100".into(),
                },
                "no-such-profile",
            )
            .unwrap_err();
        assert_eq!(err.code, reyin::ErrorCode::EProfileNotFound);
        manager.shutdown().unwrap();
    }
    #[test]
    fn held_jobs_controls_and_engine_errors_preserve_core_behavior() {
        let dir = tempfile::tempdir().unwrap();
        let (builder, device) = builder(dir.path(), vec![]);
        let manager = Manager::from_builder(builder).unwrap();
        let printer = printer(&manager);
        let missing = reyin::PrinterId("not-registered".into());
        assert!(
            matches!(manager.printer(&missing), Err(error) if error.code == reyin::ErrorCode::EPrinterNotFound)
        );
        let stock = reyin::MediaProfile {
            schema_version: 1,
            id: reyin::ProfileId("facade-stock".into()),
            name: "Facade stock".into(),
            kind: reyin::MediaKind::DieCut,
            size: options().media_size.unwrap(),
            gap_or_mark: None,
            labels_across: 1,
            column_gap: Um(0),
            corner_radius: Um(0),
            margins: Default::default(),
            dpi: reyin::media::DpiChoice::UsePrinter,
            options: Default::default(),
            pinned_printer: None,
            vendor_code: None,
        };
        printer.set_media(reyin::Roll::Main, stock).unwrap();
        printer
            .apply_settings(&PrintOptions {
                darkness_pct: Some(80),
                ..options()
            })
            .unwrap();
        let control_pages = device.printed().len();
        let id = printer
            .submit_with(reyin::SubmitRequest {
                document: document(),
                options: PrintOptions::default(),
                title: "Held fixture".into(),
                origin: reyin::JobOrigin::Api,
                hold: true,
                reprint_safe: false,
                contains_secrets: false,
                render_time: None,
                untrusted_values: false,
                value_source: Default::default(),
            })
            .unwrap();
        assert_eq!(manager.job_info(&id).unwrap().state, JobState::Held);
        let missing = reyin::JobId("00000000000000000000000000".parse().unwrap());
        assert_eq!(
            manager.job_info(&missing).unwrap_err().code,
            reyin::ErrorCode::EJobNotFound
        );
        // Core only permits holding a pending job; metadata already held it.
        assert_eq!(
            manager.job_hold(&id).unwrap_err().code,
            reyin::ErrorCode::EJobNotFound
        );
        assert_eq!(
            manager.jobs(reyin::JobFilter::default()).unwrap()[0].state,
            JobState::Held
        );
        assert_eq!(
            device.printed().len(),
            control_pages,
            "holding must add no output beyond explicit settings controls"
        );
        manager.job_release(&id).unwrap();
        assert_eq!(manager.job_wait(&id).unwrap().state, JobState::Completed);
        assert_eq!(device.darkness(), Some(24));
        assert!(printer.calibrate().is_ok());
        printer.identify().unwrap();
        manager.shutdown().unwrap();
    }
    #[test]
    fn printer_alone_keeps_worker_alive_after_all_managers_drop() {
        let dir = tempfile::tempdir().unwrap();
        let (builder, device) = builder(dir.path(), vec![]);
        let manager = Manager::from_builder(builder).unwrap();
        let printer = printer(&manager);
        drop(manager);
        assert_eq!(
            printer.print(document(), options()).unwrap().state,
            JobState::Completed
        );
        assert_eq!(device.printed().len(), 3);
        drop(printer);
    }
}

#[cfg(feature = "blocking")]
#[test]
fn blocking_candidate_snapshots_preserve_provider_ids_and_legacy_discovery() {
    use std::{sync::Arc, time::Duration};
    let dir = tempfile::tempdir().unwrap();
    let device = reyin_sim::SimDevice::new(
        reyin_sim::Emulator::Zpl,
        "zebra-zd421-203",
        "candidate-facade",
    );
    let expected_ids = device.discovered().ids;
    let provider = reyin_sim::SimProvider::new();
    provider.add(device);
    let builder = reyin::Manager::builder()
        .data_dir(dir.path())
        .driver(Arc::new(reyin_driver_zpl::ZplDriver))
        .transport(Arc::new(provider));
    let manager = reyin::blocking::Manager::from_builder(builder).unwrap();
    let result: reyin::DiscoveryResult = manager
        .discover_with_candidates(Duration::from_millis(1))
        .unwrap()
        .remove(0);
    assert_eq!(result.ids, expected_ids);
    assert!(!result.printer.needs_setup);
    assert_eq!(result.candidates[0].profile_id, "zebra-zd421-203");
    assert_eq!(
        result.candidates[0].evidence,
        vec![reyin::CandidateEvidence::CatalogMatch { score: 100 }]
    );
    assert_eq!(
        manager.discover(Duration::from_millis(1)).unwrap()[0].id,
        result.printer.id
    );
    manager.shutdown().unwrap();
}
