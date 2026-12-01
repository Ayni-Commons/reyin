//! Isolated measurements: run each ignored test by exact name under a process
//! RSS monitor. These deliberately use wall time to measure throughput.
#![allow(clippy::unwrap_used)]
use reyin_core::{Document, DocumentFormat, JobState, Manager, MediaSize, PrintOptions, Um};
use reyin_model::options::Scaling;
use reyin_model::transport::{DeviceAddress, TransportKind};
use reyin_sim::{Emulator, Fault, SimDevice, SimProvider};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

async fn rig(long_label: bool) -> (tempfile::TempDir, Manager, SimDevice, reyin_core::Printer) {
    let directory = tempfile::tempdir().unwrap();
    let device = SimDevice::new(Emulator::Zpl, "zebra-zd421-203", "performance").with_faults(vec![
        Fault::SlowLink {
            bytes_per_sec: 1_500_000,
        },
    ]);
    let provider = SimProvider::new();
    provider.add(device.clone());
    let catalog = if long_label {
        // Synthetic benchmark profile only: the lab ZD421 profile supports
        // 990mm, so do not imply that a real ZD421 accepts a 2m label.
        let profiles = directory.path().join("profiles");
        std::fs::create_dir(&profiles).unwrap();
        std::fs::write(
            profiles.join("benchmark.toml"),
            include_str!(
                "../../../crates/reyin-profiles/profiles/devices/lab/zebra-zd421-203.toml"
            )
            .replace("max_length_mm = 990", "max_length_mm = 2000"),
        )
        .unwrap();
        let (catalog, issues) = reyin_profiles::Catalog::with_overrides(&profiles);
        assert!(issues.is_empty(), "{issues:?}");
        catalog
    } else {
        reyin_profiles::Catalog::builtin().clone()
    };
    let manager = Manager::builder()
        .catalog(catalog)
        .data_dir(directory.path())
        .driver(Arc::new(reyin_driver_zpl::ZplDriver))
        .transport(Arc::new(provider))
        .poll_intervals(Duration::from_secs(3600), Duration::from_secs(3600))
        .build()
        .await
        .unwrap();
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
    (directory, manager, device, printer)
}

#[tokio::test]
#[ignore = "isolated process peak-RSS measurement; run explicitly under time -l"]
async fn continuous_two_metre_peak_rss() {
    let (_dir, manager, device, printer) = rig(true).await;
    let job = printer
        .submit(
            Document::Bytes {
                format: DocumentFormat::Png,
                data: include_bytes!("data/continuous_100x2000.png")
                    .as_slice()
                    .into(),
            },
            PrintOptions {
                media_size: Some(MediaSize {
                    width: Um::from_mm(100),
                    length: None,
                }),
                // Auto is downscale-only (PWG auto-fit), so pin Fit for this
                // deliberate 2 m continuous page.
                scaling: Some(Scaling::Fit),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(job.wait().await.unwrap().state, JobState::Completed);
    let pages = device.printed();
    assert_eq!(pages.len(), 1);
    let length_um = u64::from(pages[0].length) * 25_400 / u64::from(pages[0].dpi);
    assert!(
        (1_998_000..=2_002_000).contains(&length_um),
        "measured label must be nominally 2m, got {length_um}um"
    );
    assert!(pages[0].raster.iter().any(|b| *b != 0));
    eprintln!(
        "continuous width={} length={} dpi={} nominal_length_um={length_um}; process peak RSS includes simulator/test harness",
        pages[0].width, pages[0].length, pages[0].dpi
    );
    manager.shutdown().await.unwrap();
}

#[tokio::test]
#[ignore = "wall-time latency measurement; run explicitly with an idle host"]
async fn warm_four_by_six_first_label_latency() {
    let (_dir, manager, device, printer) = rig(false).await;
    let options = PrintOptions {
        media_size: Some(MediaSize {
            width: Um(101_600),
            length: Some(Um(152_400)),
        }),
        ..Default::default()
    };
    let input = reyin_fixtures::input("gradient_400x300.png");
    let warmup = printer
        .submit(
            Document::Bytes {
                format: DocumentFormat::Png,
                data: input.clone().into(),
            },
            options.clone(),
        )
        .await
        .unwrap();
    assert_eq!(warmup.wait().await.unwrap().state, JobState::Completed);
    let start = Instant::now();
    let job = printer
        .submit(
            Document::Bytes {
                format: DocumentFormat::Png,
                data: input.into(),
            },
            options,
        )
        .await
        .unwrap();
    assert_eq!(job.wait().await.unwrap().state, JobState::Completed);
    let elapsed = start.elapsed();
    assert_eq!(device.printed().len(), 2);
    eprintln!(
        "warm 4x6 submit-to-confirmed={}ms; simulator link=1500000 bytes/s (USB full-speed nominal), no mechanical delay",
        elapsed.as_millis()
    );
    assert!(
        elapsed <= Duration::from_millis(1500),
        "warm first-label target exceeded: {elapsed:?}"
    );
    manager.shutdown().await.unwrap();
}
